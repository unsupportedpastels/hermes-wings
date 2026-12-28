//! Regression tests for c78524ca streaming events, session list parsing, and
//! slash command execution / fallback behavior.
use super::*;
use crate::core::slash;

fn online(modern: bool) -> (Client, tokio::sync::mpsc::UnboundedReceiver<Command>) {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    c.connect(Connection {
        url: "http://127.0.0.1:1".into(),
        token: "synthetic".into(),
        profile: "qa".into(),
        oauth: true,
    });
    c.event(Event::Connecting(String::new()));
    if modern {
        c.event(Event::Notification {
            method: "event".into(),
            params: json!({
                "type": "gateway.ready",
                "payload": {"session_authority": true, "resumed_handshake": true}
            }),
        });
    }
    c.event(Event::Connected);
    while rx.try_recv().is_ok() {}
    (c, rx)
}

fn drain_rpcs(rx: &mut tokio::sync::mpsc::UnboundedReceiver<Command>) -> Vec<(u64, String, Value)> {
    let mut out = Vec::new();
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { id, method, params } = cmd {
            out.push((id, method, params));
        }
    }
    out
}

fn make_chat(id: &str, busy: bool) -> Chat {
    Chat {
        id: id.into(),
        busy,
        ..Default::default()
    }
}

#[test]
fn chat_message_complete_billing_field_and_usage_window() {
    let mut chat = make_chat("s1", true);
    chat.receive(&json!({
        "type": "message.complete",
        "payload": {
            "text": "quota hit",
            "status": "complete",
            "admission_id": "a1",
            "billing": {
                "provider": "nous",
                "provider_label": "Nous",
                "is_nous": true,
                "message": "Out of credits",
                "billing_url": "https://portal.example/billing"
            }
        }
    }));
    let block = chat.billing_block.as_ref().expect("billing block parsed");
    assert_eq!(block.provider, "nous");
    assert_eq!(block.message, "Out of credits");

    let mut windowed = make_chat("s2", true);
    windowed.receive(&json!({
        "type": "message.complete",
        "payload": {
            "text": "limit",
            "status": "error",
            "admission_id": "a2",
            "error_surface": {"code": "usage_window", "kind": "quota"},
            "billing": {
                "provider": "nous",
                "message": "Suppressed for usage_window"
            }
        }
    }));
    assert!(windowed.billing_block.is_none());

    let mut err_chat = make_chat("s3", true);
    err_chat.receive(&json!({
        "type": "error",
        "payload": {
            "message": "",
            "billing": {"provider": "openai", "message": "Add funds"}
        }
    }));
    assert!(!err_chat.busy);
    assert_eq!(
        err_chat.rows.last().expect("error row").text,
        "The turn failed."
    );
    assert_eq!(
        err_chat
            .billing_block
            .as_ref()
            .expect("error billing")
            .provider,
        "openai"
    );
}

#[test]
fn chat_response_previewed_does_not_duplicate_interim() {
    let mut chat = make_chat("s1", false);
    chat.push("user", "hi".into());
    chat.busy = true;
    chat.receive(&json!({
        "type": "message.interim",
        "payload": {"text": "Hello from interim"}
    }));
    chat.receive(&json!({
        "type": "message.complete",
        "payload": {
            "text": "Hello from interim",
            "status": "complete",
            "admission_id": "a1",
            "response_previewed": true
        }
    }));
    let assistants: Vec<&str> = chat
        .rows
        .iter()
        .filter(|r| r.role == "assistant")
        .map(|r| r.text.as_str())
        .collect();
    assert_eq!(assistants, vec!["Hello from interim"]);

    let mut missed = make_chat("s2", false);
    missed.push("user", "hi".into());
    missed.busy = true;
    missed.receive(&json!({
        "type": "message.complete",
        "payload": {
            "text": "Only copy",
            "status": "complete",
            "admission_id": "a2",
            "response_previewed": true
        }
    }));
    let assistants2: Vec<&str> = missed
        .rows
        .iter()
        .filter(|r| r.role == "assistant")
        .map(|r| r.text.as_str())
        .collect();
    assert_eq!(assistants2, vec!["Only copy"]);
}

#[test]
fn chat_stream_aborted_paused_and_interleaved_user_clears_streaming() {
    let mut chat = make_chat("s1", true);
    chat.receive(&json!({
        "type": "message.delta",
        "payload": {"text": "partial"}
    }));
    assert!(chat.rows.iter().any(|r| r.streaming));
    chat.push("user", "interleaved steer".into());
    chat.receive(&json!({
        "type": "message.complete",
        "payload": {"text": "", "status": "aborted", "admission_id": "a1"}
    }));
    assert!(!chat.busy);
    assert!(chat.stream.is_none());
    assert!(chat.rows.iter().all(|r| !r.streaming));
    assert_eq!(chat.rows.last().expect("stopped").text, "Stopped");

    let mut paused = make_chat("s2", true);
    paused.receive(&json!({
        "type": "message.complete",
        "payload": {
            "text": "",
            "status": "interrupted",
            "paused": true,
            "admission_id": "a2"
        }
    }));
    assert!(!paused.busy);
    assert!(paused.rows.iter().all(|r| r.text != "Stopped"));
}

#[test]
fn chat_control_update_side_agents_terminal_close_and_title() {
    let mut chat = make_chat("s1", false);
    chat.receive(&json!({
        "type": "session.control.update",
        "payload": {"control": {"goal": {"status": "active", "title": "Ship Wave 21"}}}
    }));
    assert_eq!(
        chat.status_stack
            .control
            .snapshot
            .as_ref()
            .and_then(|s| s.goal.as_ref())
            .map(|g| g.title.as_str()),
        Some("Ship Wave 21")
    );
    chat.receive(&json!({"type": "terminal.close", "payload": {"process_id": "p1"}}));
    assert!(chat.process_refresh_needed);

    chat.receive(&json!({
        "type": "btw.complete",
        "payload": {"task_id": "t7", "question": "why?", "text": "because"}
    }));
    chat.receive(&json!({
        "type": "background.complete",
        "payload": {"task_id": "b3", "text": "done running"}
    }));
    chat.receive(&json!({
        "type": "session.title",
        "payload": {"session_id": "s1", "title": "  Renamed Chat  "}
    }));
    assert_eq!(chat.title, "Renamed Chat");
    let sys: Vec<&str> = chat
        .rows
        .iter()
        .filter(|r| r.role == "system")
        .map(|r| r.text.as_str())
        .collect();
    assert_eq!(
        sys,
        vec!["[btw \"why?\" (t7)]\nbecause", "[bg b3]\ndone running"]
    );
}

#[test]
fn chat_snapshot_restores_todo_state_and_pending_connection() {
    let snap = Chat::snapshot(&json!({
        "session_id": "s1",
        "stored_session_id": "st1",
        "running": false,
        "messages": [],
        "todo_state": {
            "revision": 3,
            "todos": [{"id": "1", "content": "audit events", "status": "completed"}]
        },
        "pending_connection": {
            "op_id": "op1",
            "tool_name": "mcp_login",
            "status": "pending",
            "label": "Connect service"
        }
    }));
    assert_eq!(snap.status_stack.retained_todos.len(), 1);
    assert!(snap.status_stack.todos.is_empty());
    assert!(snap.cards.connection.is_some());
}

#[test]
fn events_voice_stopped_stop_terminal_display_lease_and_session_title() {
    let (mut c, mut rx) = online(true);
    c.chat.id = "s1".into();
    c.chat.generation = 2;
    c.sessions.push(Session {
        id: "s1".into(),
        title: "Old".into(),
        detail: String::new(),
        active_at: 0.0,
        busy: false,
    });
    c.draft = "stop listening".into();
    c.send();
    let rpcs = drain_rpcs(&mut rx);
    let submit_id = rpcs
        .iter()
        .find(|(_, m, _)| m == "prompt.submit")
        .expect("prompt.submit")
        .0;
    assert!(c.chat.busy);
    c.event(Event::Result {
        id: submit_id,
        result: Ok(json!({"voice_stopped": true})),
    });
    assert!(!c.chat.busy);
    assert!(c.error.is_empty());
    assert!(c.chat.rows.is_empty());

    c.chat.busy = true;
    c.chat.generation = 2;
    c.stop();
    let rpcs = drain_rpcs(&mut rx);
    let stop_id = rpcs
        .iter()
        .find(|(_, m, _)| m == "session.interrupt")
        .expect("session.interrupt")
        .0;
    c.event(Event::Result {
        id: stop_id,
        result: Ok(json!({
            "ref": {"session_id": "s1"},
            "execution_state": "terminal",
            "execution_generation": 3
        })),
    });
    assert!(!c.chat.busy);

    c.event(Event::Notification {
        method: "event".into(),
        params: json!({
            "type": "display.lease",
            "payload": {"profile_key": "other", "lease": {"holder": "agent"}}
        }),
    });
    assert!(!c.agent_screens.contains_key("qa"));

    c.event(Event::Notification {
        method: "event".into(),
        params: json!({
            "type": "session.title",
            "session_id": "s1",
            "payload": {"session_id": "s1", "title": "Fresh Title"}
        }),
    });
    assert_eq!(c.sessions[0].title, "Fresh Title");
}

#[test]
fn sessions_list_empty_preserves_error_and_parses_c78524ca_fields() {
    let (mut c, mut rx) = online(true);
    c.error = "existing banner".into();
    c.pending
        .retain(|_, p| !matches!(p.action, Action::List { .. }));
    c.list(false);
    let rpcs = drain_rpcs(&mut rx);
    for (id, method, _) in rpcs {
        assert_eq!(method, "session.list");
        c.event(Event::Result {
            id,
            result: Ok(json!({"sessions": [], "next_cursor": ""})),
        });
    }
    assert!(c.sessions.is_empty());
    assert_eq!(c.error, "existing banner");

    c.pending
        .retain(|_, p| !matches!(p.action, Action::List { .. }));
    c.list(false);
    let rpcs = drain_rpcs(&mut rx);
    for (id, _, params) in rpcs {
        let rows = if params["scope"] == "stored" {
            json!([
                {
                    "id": "legacy-id",
                    "updated_at": 1700000123.0,
                    "actual_cost_usd": 0.42,
                    "archived": 1,
                    "parent_session_id": "root-1",
                    "project_id": "proj-9",
                    "pinned": true,
                    "message_count": 2
                },
                {
                    "session_id": "canon-id",
                    "id": "canon-row",
                    "ended_at": 1700000999.0,
                    "archived": true,
                    "message_count": 1
                },
                {}
            ])
        } else {
            json!([])
        };
        c.event(Event::Result {
            id,
            result: Ok(json!({"sessions": rows, "next_cursor": ""})),
        });
    }
    assert_eq!(c.sessions.len(), 2);
    let legacy = c
        .sessions
        .iter()
        .find(|s| s.id == "legacy-id")
        .expect("legacy");
    assert!((legacy.active_at - 1700000123.0).abs() < 1e-6);
    let ext = c.session_extras.get("legacy-id").expect("extras");
    assert!((ext.cost_usd - 0.42).abs() < 1e-6);
    assert!(ext.archived);
    assert_eq!(ext.parent_session_id.as_deref(), Some("root-1"));
    assert_eq!(ext.project_id.as_deref(), Some("proj-9"));
    let canon = c
        .sessions
        .iter()
        .find(|s| s.id == "canon-id")
        .expect("canon");
    assert!((canon.active_at - 1700000999.0).abs() < 1e-6);
    assert!(c.session_extras["canon-id"].archived);
}

#[test]
fn slash_title_falls_back_to_slash_exec_and_command_dispatch() {
    let (mut c, mut rx) = online(false);
    c.chat.id = "s1".into();
    assert!(c.execute_slash("/title My New Title".into()));
    let (id1, m1, p1) = drain_rpcs(&mut rx).pop().expect("session.title");
    assert_eq!(m1, "session.title");
    assert_eq!(p1["title"], "My New Title");

    c.event(Event::Result {
        id: id1,
        result: Err("unknown method: session.title — not available on this Hermes backend".into()),
    });
    let (id2, m2, p2) = drain_rpcs(&mut rx).pop().expect("slash.exec");
    assert_eq!(m2, "slash.exec");
    assert_eq!(p2["command"], "title My New Title");

    c.event(Event::Result {
        id: id2,
        result: Err("unknown method: slash.exec".into()),
    });
    let (_, m3, p3) = drain_rpcs(&mut rx).pop().expect("command.dispatch");
    assert_eq!(m3, "command.dispatch");
    assert_eq!(p3["name"], "title");
    assert_eq!(p3["arg"], "My New Title");
}

#[test]
fn slash_help_renders_c78524ca_catalog_categories_and_skills() {
    let catalog = json!({
        "categories": [
            {"name": "Session", "pairs": [["/status", "Show session status"]]}
        ],
        "pairs": [
            ["status", "Duplicate without slash"],
            ["/custom", "Extra command"],
            ["/deploy", "Deploy helper"]
        ],
        "commands": {"/status": {"usage": "/status"}},
        "skills": {"/deploy": {"usage": "/deploy", "origin": "user"}}
    });
    let rendered = slash::render_catalog(&catalog);
    assert!(rendered.contains("Commands:"));
    assert!(rendered.contains("/status —"));
    assert_eq!(rendered.matches("/status").count(), 1);
    assert!(rendered.contains("/custom — Extra command"));
    assert!(rendered.contains("Skills:"));
    assert!(rendered.contains("/deploy — Deploy helper"));
    assert!(!rendered.contains("No commands available."));
}

#[test]
fn slash_compact_model_unknown_offline_and_bare_slash() {
    let (mut c, mut rx) = online(true);
    c.chat.id = "s1".into();
    c.chat.revision = 4;
    c.chat.generation = 2;
    assert!(c.execute_slash("/compact auth flow".into()));
    let (_, m1, p1) = drain_rpcs(&mut rx).pop().expect("session.mutate");
    assert_eq!(m1, "session.mutate");
    assert_eq!(p1["operation"], "compress");
    assert_eq!(p1["expected_revision"], 4);
    assert_eq!(p1["expected_generation"], 2);
    assert_eq!(p1["payload"]["focus"], "auth flow");

    assert!(c.execute_slash("/model gpt-4o --provider openai".into()));
    let (_, mm, mp) = drain_rpcs(&mut rx).pop().expect("model mutate");
    assert_eq!(mm, "session.mutate");
    assert_eq!(mp["operation"], "model");
    assert_eq!(mp["payload"]["model"], "gpt-4o");
    assert_eq!(mp["payload"]["provider"], "openai");

    assert!(c.execute_slash("/unknowncmd arg1".into()));
    let (_, um, up) = drain_rpcs(&mut rx).pop().expect("unknown forward");
    assert_eq!(um, "slash.exec");
    assert_eq!(up["command"], "unknowncmd arg1");

    c.draft = "/".into();
    assert!(!c.slash_send());
    assert_eq!(c.draft, "/");

    let (mut legacy, mut lrx) = online(false);
    legacy.chat.id = "s1".into();
    assert!(legacy.execute_slash("/compact".into()));
    for expected in ["session.compress", "session.mutate"] {
        let (lid, lm, lp) = drain_rpcs(&mut lrx).pop().expect(expected);
        assert_eq!(lm, expected);
        if expected == "session.mutate" {
            assert_eq!(lp["operation"], "compress");
        }
        legacy.event(Event::Result {
            id: lid,
            result: Err(format!("unknown method: {expected}")),
        });
    }
    let (_, lm3, lp3) = drain_rpcs(&mut lrx).pop().expect("legacy slash.exec");
    assert_eq!(lm3, "slash.exec");
    assert_eq!(lp3["command"], "compact");

    let (tx, _orx) = tokio::sync::mpsc::unbounded_channel();
    let mut off = Client::new(tx);
    assert!(off.execute_slash("/status".into()));
    assert!(off.creating_slash.is_none());
    assert!(
        off.chat
            .rows
            .last()
            .expect("offline row")
            .text
            .contains("Offline.")
    );
    assert!(off.execute_slash("/stop".into()));
    assert_eq!(
        off.chat.rows.last().expect("stop row").text,
        "No active turn to stop."
    );
}

#[test]
fn commands_lost_eagerly_clears_steering_ids_for_disconnected_slot() {
    let (mut c, _rx) = online(true);
    let slot = c.slot;
    c.tabs[0].queue.steering_ids = vec!["q1".into()];
    let mut sibling = Tab::new(1);
    sibling.slot = slot;
    sibling.queue.steering_ids = vec!["q2".into()];
    let mut other_slot = Tab::new(2);
    other_slot.slot = slot + 99;
    other_slot.queue.steering_ids = vec!["keep".into()];
    c.tabs.push(sibling);
    c.tabs.push(other_slot);

    c.lost("socket reset".into());
    assert!(c.pending.is_empty());
    assert!(c.tabs[0].queue.steering_ids.is_empty());
    assert!(c.tabs[1].queue.steering_ids.is_empty());
    assert_eq!(c.tabs[2].queue.steering_ids, vec!["keep"]);
}

#[test]
fn commands_stop_run_hold_queue_respects_park_queue_and_support() {
    let (mut c, mut rx) = online(true);
    c.chat.id = "s1".into();
    c.chat.busy = true;
    c.chat.generation = 4;
    c.chat.hold_supported = true;
    c.queue.entries.push(queue::QueuedPrompt {
        id: "q1".into(),
        text: "send now".into(),
        attachments: vec![],
        expanded: false,
        reply_to: None,
    });

    assert!(c.send_queued_now("q1"));
    let (_, m1, p1) = drain_rpcs(&mut rx).pop().expect("interrupt without hold");
    assert_eq!(m1, "session.interrupt");
    assert_eq!(p1["session_id"], "s1");
    assert_eq!(p1["execution_generation"], 4);
    assert!(p1.get("hold_queue").is_none());
    assert!(!c.queue.parked);

    c.pending.clear();
    c.stop_run(None);
    let (_, _, p_false) = drain_rpcs(&mut rx).pop().expect("stop_run(None)");
    assert!(p_false.get("hold_queue").is_none());

    c.pending.clear();
    c.stop();
    let (_, m2, p2) = drain_rpcs(&mut rx).pop().expect("interrupt with hold");
    assert_eq!(m2, "session.interrupt");
    assert_eq!(p2["hold_queue"], json!(true));
    assert!(c.queue.parked);

    c.pending.clear();
    c.queue.parked = false;
    c.chat.hold_supported = false;
    c.stop();
    let (_, _, p3) = drain_rpcs(&mut rx).pop().expect("interrupt unsupported");
    assert!(p3.get("hold_queue").is_none());
    assert!(c.queue.parked);
}

#[test]
fn tool_lifecycle_id_fallback_steer_boundary_dedupe_and_reuse() {
    let mut chat = make_chat("s1", true);
    chat.receive(&json!({
        "type": "tool.start",
        "payload": {"tool_id": "c1", "name": "terminal", "args": {"command": "echo hi"}}
    }));
    let first_key = chat.rows[0].key;
    assert!(chat.rows[0].streaming);
    chat.push("user", "interleaved steer".into());
    chat.receive(&json!({
        "type": "tool.complete",
        "payload": {
            "tool_call_id": "c1",
            "duration_s": 0.25,
            "is_error": false,
            "result": "{\"output\":\"ok\",\"error\":\"\"}"
        }
    }));
    let tools: Vec<&Row> = chat.rows.iter().filter(|r| r.role == "tool").collect();
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0].key, first_key);
    assert!(!tools[0].streaming);
    assert_eq!(tools[0].tool_name, "terminal");
    let meta = tools[0].tool.as_ref().expect("tool meta");
    assert_eq!(meta.name, "terminal");
    assert_eq!(meta.duration_ms, Some(250));
    assert_eq!(meta.detail, "ok");
    assert!(!meta.is_error);
    assert!(chat.status.is_empty());

    let mut dedupe = make_chat("s2", true);
    dedupe.receive(&json!({
        "type": "tool.start",
        "payload": {"tool_id": "w1", "name": "web_search"}
    }));
    let dup_payload = json!({
        "type": "tool.complete",
        "payload": {
            "tool_id": "w1",
            "name": "web_search",
            "inline_diff": "+line",
            "result": {"results": [{"title": "T", "url": "https://example.invalid"}]}
        }
    });
    dedupe.receive(&dup_payload);
    let text_once = dedupe.rows[0].text.clone();
    dedupe.receive(&dup_payload);
    assert_eq!(dedupe.rows.len(), 1);
    assert_eq!(dedupe.rows[0].text, text_once);
    assert_eq!(dedupe.rows[0].tool.as_ref().unwrap().search_hits.len(), 1);

    let mut reuse = make_chat("s3", true);
    for out in ["step 1", "step 2"] {
        reuse.receive(
            &json!({"type": "tool.start", "payload": {"tool_id": "c0", "name": "terminal"}}),
        );
        reuse.receive(&json!({"type": "tool.complete", "payload": {"tool_id": "c0", "name": "terminal", "result": out}}));
    }
    assert_eq!(reuse.rows.len(), 2);
    assert_eq!(reuse.rows[0].tool.as_ref().unwrap().detail, "step 1");
    assert_eq!(reuse.rows[1].tool.as_ref().unwrap().detail, "step 2");

    reuse.push("user", "next turn".into());
    reuse.receive(&json!({"type": "tool.complete", "payload": {"tool_id": "c0", "name": "terminal", "result": "turn 2"}}));
    assert_eq!(reuse.rows.len(), 4);
    assert_eq!(reuse.rows[1].tool.as_ref().unwrap().detail, "step 2");
    assert_eq!(reuse.rows[3].tool.as_ref().unwrap().detail, "turn 2");
}

#[test]
fn tool_lifecycle_missing_ids_parallel_fifo_and_status() {
    let mut chat = make_chat("s1", true);
    chat.receive(&json!({"type": "tool.start", "payload": {"tool_id": "", "name": "terminal", "context": "first"}}));
    chat.receive(&json!({"type": "tool.start", "payload": {"tool_id": "", "name": "terminal", "context": "second"}}));
    chat.receive(&json!({"type": "tool.complete", "payload": {"tool_id": "", "name": "terminal", "context": "first", "result": "1"}}));
    assert!(!chat.rows[0].streaming);
    assert!(chat.rows[1].streaming);
    assert_eq!(chat.status, "Running command");
    chat.receive(&json!({"type": "tool.complete", "payload": {"tool_id": "", "name": "terminal", "result": "2"}}));
    assert!(!chat.rows[1].streaming);
    assert!(chat.status.is_empty());

    let mut adopt = make_chat("s2", true);
    adopt.receive(&json!({"type": "tool.start", "payload": {"name": "read_file"}}));
    adopt.receive(&json!({"type": "tool.complete", "payload": {"tool_id": "r1", "name": "read_file", "result": "ok"}}));
    assert_eq!(adopt.rows.len(), 1);
    assert!(!adopt.rows[0].streaming);
    assert_eq!(adopt.rows[0].tool.as_ref().unwrap().tool_call_id, "r1");

    let mut guarded = make_chat("s3", true);
    guarded.receive(
        &json!({"type": "tool.start", "payload": {"tool_id": "keep", "name": "terminal"}}),
    );
    guarded.receive(&json!({"type": "tool.complete", "payload": {"tool_id": "other", "name": "terminal", "result": "x"}}));
    assert_eq!(guarded.rows.len(), 2);
    assert!(guarded.rows[0].streaming);
    assert!(!guarded.rows[1].streaming);
    assert_eq!(guarded.status, "Running command");
    guarded
        .receive(&json!({"type": "tool.complete", "payload": {"name": "terminal", "result": "y"}}));
    assert!(!guarded.rows[0].streaming);
    assert_eq!(guarded.rows[0].tool.as_ref().unwrap().tool_call_id, "keep");
    assert!(guarded.status.is_empty());

    let mut parallel = make_chat("s4", true);
    parallel
        .receive(&json!({"type": "tool.start", "payload": {"tool_id": "t1", "name": "terminal"}}));
    parallel
        .receive(&json!({"type": "tool.start", "payload": {"tool_id": "t2", "name": "read_file"}}));
    parallel.receive(
        &json!({"type": "tool.complete", "payload": {"tool_id": "t1", "name": "terminal"}}),
    );
    assert_eq!(parallel.status, "Reading file");
    parallel.receive(
        &json!({"type": "tool.complete", "payload": {"tool_id": "t2", "name": "read_file"}}),
    );
    assert!(parallel.status.is_empty());

    let mut lone = make_chat("s5", true);
    lone.receive(&json!({"type": "tool.start", "payload": {"name": "read_file"}}));
    lone.receive(&json!({"type": "tool.complete", "payload": {"result": "done"}}));
    assert_eq!(lone.rows.len(), 1);
    assert!(!lone.rows[0].streaming);
    assert_eq!(lone.rows[0].tool_name, "read_file");

    let mut ambig = make_chat("s6", true);
    ambig.receive(&json!({"type": "tool.start", "payload": {"name": "read_file"}}));
    ambig.receive(&json!({"type": "tool.start", "payload": {"name": "terminal"}}));
    ambig.receive(&json!({"type": "tool.complete", "payload": {"result": "done"}}));
    assert!(ambig.rows[0].streaming && ambig.rows[1].streaming);
}

#[test]
fn tool_lifecycle_errors_image_path_args_utf8_history_and_finish() {
    let mut chat = make_chat("s1", true);
    let long_utf8 = "café naïve 🚀 日本語 ".repeat(20);
    chat.receive(&json!({
        "type": "tool.start",
        "payload": {"tool_id": "e1", "name": "terminal", "context": long_utf8, "args": {"command": "echo 🚀"}}
    }));
    chat.receive(&json!({
        "type": "tool.complete",
        "payload": {
            "tool_id": "e1",
            "name": "terminal",
            "args": {},
            "is_error": true,
            "error": "failed: café 🚀",
            "result": "",
            "result_text": "stderr: naïve 日本語",
            "image_path": "/tmp/should-ignore-on-error.png"
        }
    }));
    let meta = chat.rows[0].tool.as_ref().unwrap();
    assert!(!chat.rows[0].streaming);
    assert!(meta.is_error);
    assert!(meta.args_json.as_deref().unwrap().contains("echo 🚀"));
    assert_eq!(meta.detail, "stderr: naïve 日本語");
    assert!(meta.image_url.is_none());

    chat.receive(&json!({
        "type": "tool.complete",
        "payload": {
            "tool_id": "img1",
            "name": "image_generate",
            "result": {"image": "/tmp/out.png"},
            "image_path": "/tmp/out.png"
        }
    }));
    let img_meta = chat.rows[1].tool.as_ref().unwrap();
    assert_eq!(img_meta.image_url.as_deref(), Some("/tmp/out.png"));
    assert_eq!(chat.rows[1].media.len(), 1);

    let snap = Chat::snapshot(&json!({
        "session_id": "h1",
        "running": false,
        "messages": [{"role": "tool", "tool_call_id": "hc1", "tool_name": "read_file", "content": "1|hi"}]
    }));
    assert_eq!(snap.rows[0].tool_name, "read_file");
    assert_eq!(snap.rows[0].tool.as_ref().unwrap().tool_call_id, "hc1");

    let mut lost = make_chat("s2", true);
    lost.receive(
        &json!({"type": "tool.start", "payload": {"tool_id": "hang", "name": "terminal"}}),
    );
    lost.push("user", "steer".into());
    lost.finish();
    assert!(lost.rows.iter().all(|r| !r.streaming));
    assert!(lost.status.is_empty());
}

#[test]
fn chat_info_mid_turn_pending_and_resume_reasoning_started() {
    let u = json!({"role":"user","content":"go"});
    let t = json!({"role":"tool","tool_call_id":"t1","name":"ls","content":"ok"});
    let mk = |m| json!({"session_id":"s","stored_session_id":"s","replay_epoch":"ep","execution_generation":1,"running":true,"pending":[{"status":"started","text":"go","admission_id":"a1"}],"messages":m});
    let r = json!([u, {"role":"assistant","reasoning":"plan","content":null}, t]);
    let mid = Chat::snapshot(&mk(r));
    let au = |m| Chat::snapshot(&mk(m)).active_user;
    let stop = |(k, v)| au(json!([u, {"role":k,"content":v}, t])) == Some(3);
    let st = [("assistant", "ok"), ("error", "e"), ("user", "x")];
    assert!((mid.rows.len(), mid.active_user) == (3, Some(0)) && st.into_iter().all(stop));
    let t0 = std::time::Instant::now() - std::time::Duration::from_secs(5);
    let (mut c, mut d, mut p) = (online(false).0, make_chat("s", true), make_chat("s", true));
    c.chat = Chat::snapshot(&mk(json!([])));
    let e = json!([{"type":"reasoning.delta","seq":1,"payload":{"text":"t"}},{"type":"reasoning.delta","seq":2,"payload":{"text":"+"}},{"type":"tool.start","seq":3,"payload":{"tool_id":"t2"}}]);
    c.chat.receive(&e[0]);
    c.chat.reasoning_started = Some(t0);
    c.install_snapshot(&mk(json!([u, t])), false);
    let ri = c.chat.reasoning.expect("rearmed");
    assert_eq!(c.chat.reasoning_started, Some(t0));
    c.chat.receive(&e[1]);
    c.chat.receive(&e[2]);
    assert!(c.chat.rows[ri].duration_ms.is_some_and(|ms| ms >= 5_000));
    (d.admission, p.admission) = ("a2".into(), "a1".into());
    (p.reasoning, p.reasoning_started) = (Some(0), Some(t0));
    d.resume_stream(&p);
    p.finish();
    assert!(d.reasoning_started.is_none() && p.reasoning_started.is_none());
}
