//! Stored and live rows through the projection used by the open chat.
use super::featured_models_tests::{fresh_client, fresh_live};
use super::*;
use crate::live_project::project_client_at;
use wings_protocol::core::Chat;
use wings_shell::model::ShellState;
use wings_transcript::find::message_searchable_text_in;
use wings_transcript::model::TranscriptAction;
use wings_ui::work;

const HEARTBEAT: &str = "[Heartbeat — recurring instruction, fires every 10m]\nCheck the queue.";
const NUDGE: &str = "[System: the tool call stream was cut; continue.]";

fn call(id: &str, name: &str) -> [Value; 2] {
    [
        json!({"role":"assistant","content":null,"tool_calls":[{"id":id,"type":"function",
               "function":{"name":name,"arguments":"{}"}}]}),
        json!({"role":"tool","tool_name":name,"name":name,"tool_call_id":id,
               "content":r#"{"output":"ok","exit_code":0}"#}),
    ]
}

fn history() -> Vec<Value> {
    let mut rows = vec![json!({"role":"user","content":"compare"})];
    rows.extend(call("c1", "terminal"));
    rows.push(json!({"role":"assistant","content":"ORIGINAL ANSWER"}));
    rows
}

fn client(rows: Vec<Value>) -> Client {
    let mut client = fresh_client();
    client.phase = Phase::Online;
    client.tabs[0].chat = Chat::snapshot(&json!({"session_id":"synthetic","messages":rows}));
    client
}

fn project(c: &Client, live: &mut LiveState, ws: &mut LoadedWorkspace) {
    project_client_at(c, live, ws, &mut ShellState::default(), 1_700_000_000);
}

fn cold(c: &Client) -> TranscriptState {
    let mut ws = LoadedWorkspace::empty(None);
    project(c, &mut fresh_live(), &mut ws);
    ws.transcript
}

fn check_disclosures(state: &mut TranscriptState) {
    let tail = message_searchable_text_in(state, 4);
    assert!(!tail.is_empty());
    assert_eq!(message_searchable_text_in(state, 2), "ORIGINAL ANSWER");
    assert!(
        [1, 3]
            .iter()
            .all(|&i| message_searchable_text_in(state, i).is_empty())
    );
    for (row, expected) in [
        (1, [true, false]),
        (3, [true, true]),
        (1, [false, true]),
        (3, [false, false]),
    ] {
        let id = state.messages[row].id.clone();
        assert!(state.apply_action(&TranscriptAction::ToggleWork(id)));
        assert_eq!(
            [1, 3].map(|i| !message_searchable_text_in(state, i).is_empty()),
            expected
        );
        assert_eq!(message_searchable_text_in(state, 2), "ORIGINAL ANSWER");
        assert_eq!(message_searchable_text_in(state, 4), tail);
    }
}

#[test]
fn heartbeat_separates_work_but_recovery_continues_it() {
    crate::install_test_guards();
    for prompts in [&[NUDGE][..], &[HEARTBEAT], &[HEARTBEAT, NUDGE]] {
        let mut rows = history();
        rows.extend(
            prompts
                .iter()
                .map(|s| json!({"role":"user","display_kind":"hidden","content":s})),
        );
        rows.extend(call("c2", "terminal"));
        rows.push(json!({"role":"assistant","content":"LATER REPLY"}));
        let mut state = cold(&client(rows));
        assert_eq!(message_searchable_text_in(&state, 4), "LATER REPLY");
        if prompts[0] == NUDGE {
            assert_eq!(message_searchable_text_in(&state, 2), "");
            let first = state.messages[1].id.clone();
            assert!(state.apply_action(&TranscriptAction::ToggleWork(first)));
            assert!((1..=3).all(|i| !message_searchable_text_in(&state, i).is_empty()));
        } else {
            check_disclosures(&mut state);
        }
    }
}

#[test]
fn failed_turn_card_keeps_the_partial_reply_between_calls() {
    crate::install_test_guards();
    let mut rows = history();
    rows.extend(call("c2", "terminal"));
    rows.push(
        json!({"role":"assistant","display_kind":"failed_turn","content":"Turn closed.",
        "display_metadata":{"error":"Free allowance used.","error_surface":{"layer":"provider",
        "code":"free_plan_limit","message":"Free allowance used."}}}),
    );
    let mut state = cold(&client(rows));
    let card = state.messages[4].error_card.as_ref().unwrap();
    assert!(!card.body.is_empty());
    assert_eq!(state.messages[4].content, card.body);
    check_disclosures(&mut state);
}

#[test]
fn hidden_wake_cannot_attach_to_the_previous_turn_even_after_a_silent_call() {
    crate::install_test_guards();
    let mut rows = history();
    rows.pop();
    rows.push(json!({"role":"user","display_kind":"hidden","content":HEARTBEAT}));
    rows.extend(call("silent", "todo_list"));
    rows.extend(call("c2", "terminal"));
    let mut state = cold(&client(rows));
    let counts: Vec<_> = state.messages.iter().map(|m| m.tool_calls.len()).collect();
    assert_eq!(counts, [0, 1, 1]);
    let wake = state.messages[2].id.clone();
    assert!(state.apply_action(&TranscriptAction::ToggleWork(wake)));
    assert!(message_searchable_text_in(&state, 1).is_empty());
    assert!(!message_searchable_text_in(&state, 2).is_empty());
}

#[test]
fn filtered_wake_survives_the_finished_prefix_and_a_streamed_tail() {
    crate::install_test_guards();
    let mut c = client(history());
    c.show_reasoning = false;
    let mut live = fresh_live();
    let mut ws = LoadedWorkspace::empty(None);
    for (kind, payload) in [
        ("message.start", json!({"turn_id":"wake"})),
        ("reasoning.delta", json!({"text":"filtered thought"})),
        ("message.delta", json!({"text":"Progress"})),
        ("message.delta", json!({"text":" update"})),
        ("tool.start", json!({"tool_id":"c2","name":"terminal"})),
        (
            "tool.complete",
            json!({"tool_id":"c2","name":"terminal","result":"ok"}),
        ),
        ("message.delta", json!({"text":"LATER REPLY"})),
        (
            "message.complete",
            json!({"text":"LATER REPLY","duration_ms":12000}),
        ),
    ] {
        c.tabs[0]
            .chat
            .receive(&json!({"type":kind,"payload":payload}));
        let before = work::so_far();
        project(&c, &mut live, &mut ws);
        let projected = work::so_far().rows_projected - before.rows_projected;
        let tr = &ws.transcript;
        if payload["text"] == " update" {
            assert_eq!(projected, 1);
            assert_eq!(tr.messages[3].work_stretch, c.tabs[0].chat.rows[3].key);
        }
        let rebuilt = cold(&c);
        assert_eq!(tr.messages, rebuilt.messages, "{kind}");
        assert_eq!(
            message_searchable_text_in(tr, 2),
            "ORIGINAL ANSWER",
            "{kind}"
        );
    }
    assert!(c.tabs[0].chat.rows[3].after_hidden_prompt);
    assert_eq!(message_searchable_text_in(&ws.transcript, 3), "");
    assert_eq!(message_searchable_text_in(&ws.transcript, 5), "LATER REPLY");
}

#[test]
fn receipt_keeps_both_answers_searchable_when_the_background_start_was_missed() {
    use wings_protocol::api::Event;
    crate::install_test_guards();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    c.phase = Phase::Online;
    c.show_reasoning = false;
    let chat = &mut c.tabs[0].chat;
    chat.id = "s1".into();
    chat.stored = "s1".into();
    chat.begin("Compare".into(), "q".into());
    let mut live = fresh_live();
    let mut ws = LoadedWorkspace::empty(None);
    let tool = |id| json!({"name":"terminal", "tool_id":id, "result":"ok"});
    for (seq, kind, payload) in [
        (1, "message.start", json!({"turn_id":"a"})),
        (2, "tool.complete", tool("c1")),
        (
            3,
            "message.complete",
            json!({"text":"ORIGINAL ANSWER", "duration_ms":12000,
            "persisted_turn":{"row_ids":[1,2,3]}}),
        ),
        // The wake's first row is filtered, and its visible calls coalesce.
        (5, "reasoning.delta", json!({"text":"filtered"})),
        (6, "tool.start", tool("c2")),
        (7, "tool.complete", tool("c2")),
        (8, "tool.complete", tool("c3")),
        (9, "message.delta", json!({"text":"LATER"})),
        (10, "message.delta", json!({"text":" REPLY"})),
        (
            11,
            "message.complete",
            json!({"text":"LATER REPLY", "duration_ms":30000}),
        ),
    ] {
        c.event(Event::Notification {
            method: "event".into(),
            params: json!({"session_id":"s1", "seq":seq, "type":kind, "payload":payload}),
        });
        let before = work::so_far();
        project(&c, &mut live, &mut ws);
        if seq == 10 {
            assert_eq!(work::so_far().rows_projected - before.rows_projected, 1);
        }
        assert_eq!(ws.transcript.messages, cold(&c).messages, "{seq}");
        assert!(!c.tabs[0].history.is_loading());
    }
    let mut reads = Vec::new();
    while let Ok(command) = rx.try_recv() {
        if let wings_protocol::api::Command::Rpc { method, .. } = command {
            reads.push(method);
        }
    }
    // The usual list refresh per completion, no extra read to recover the missed start.
    assert_eq!(reads, ["session.list", "session.list"]);
    let tr = &mut ws.transcript;
    assert_eq!(tr.messages[3].tool_calls.len(), 2);
    assert_eq!(message_searchable_text_in(tr, 4), "LATER REPLY");
    assert_eq!(
        wings_transcript::find::search_transcript(tr, "answer").len(),
        1
    );
    tr.selection.select_all(&tr.messages);
    assert_eq!(
        tr.selection.selected_text(&tr.messages),
        "Compare\n\nORIGINAL ANSWER\n\nLATER REPLY"
    );
    check_disclosures(tr);
}
