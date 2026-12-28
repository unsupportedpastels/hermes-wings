//! Deterministic unit and GPUI tests for inline `delegate_task` card wiring and
//! `TranscriptAction::OpenSession` routing (`QA-11 P3`).

use std::collections::HashSet;
use std::time::{Duration, Instant};

use gpui::{BorrowAppContext, VisualTestContext};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_protocol::api::{Command, Connection, Event};
use wings_protocol::core::subagents::{
    DelegateRow, DelegateRowStatus, DelegationHistory, SubagentProgress, SubagentStatus,
    delegate_rows_from_call,
};
use wings_protocol::core::{Chat, Client, Phase, ToolData};
use wings_shell::model::ShellState;
use wings_transcript::model::{
    DelegateCardStatus, MessageRole, ToolCallItem, TranscriptAction, TranscriptMessage,
};

use super::{
    elapsed_secs_since, has_active_delegate_call, maybe_refresh_active_delegate,
    merge_tab_delegate_rows, sanitize_session_id, tick_at, tick_interval,
};
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::{ProtocolClientGlobal, register_globals};
use crate::live_client::LiveState;
use crate::live_project::project_client;
use crate::live_project_rows::project_rows;
use crate::subagent_glue::SUBAGENT_LIST_POLL;
use crate::upstream::GatewayPortalUpstream;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::{RuntimeOptions, install_test_guards};

fn sample_delegate_row(id: &str, goal: &str, status: DelegateRowStatus) -> DelegateRow {
    DelegateRow {
        id: id.to_owned(),
        goal: goal.to_owned(),
        delegation_id: None,
        model: None,
        session_id: None,
        status,
        duration_ms: None,
        started_at_ms: Some(10_000),
        activity: Vec::new(),
        refused: false,
    }
}

fn sample_subagent(id: &str, goal: &str, status: SubagentStatus) -> SubagentProgress {
    SubagentProgress {
        id: id.to_owned(),
        parent_id: None,
        goal: goal.to_owned(),
        session_id: Some(format!("child-{id}")),
        delegation_id: None,
        model: Some("openai/gpt-5".to_owned()),
        status,
        task_count: 1,
        task_index: 0,
        started_at_ms: 10_000,
        updated_at_ms: 12_000,
        duration_ms: None,
        summary: None,
        current_tool: None,
        stream: vec!["Reading files".to_owned()],
    }
}

fn push_tool(
    chat: &mut Chat,
    name: &str,
    call_id: &str,
    streaming: bool,
    delegate_rows: Vec<DelegateRow>,
    result_json: Option<&str>,
    is_error: bool,
) {
    let idx = chat.push("tool", String::new());
    let mut td = ToolData {
        name: name.to_owned(),
        tool_call_id: call_id.to_owned(),
        delegate_rows,
        is_error,
        result_json: result_json.map(str::to_owned),
        ..ToolData::default()
    };
    if name == "delegate_task" && td.summary.is_empty() {
        td.summary = "Delegated".to_owned();
    }
    chat.rows[idx].streaming = streaming;
    chat.rows[idx].tool_name = name.to_owned();
    chat.rows[idx].tool = Some(td);
}

fn online_client(profile: &str) -> (Client, UnboundedReceiver<Command>) {
    let (tx, mut rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.connect(Connection {
        url: "http://127.0.0.1:18655".into(),
        token: ["test", "tok", "qa11"].join("-"),
        oauth: false,
        profile: profile.into(),
    });
    client.event(Event::Connecting("dial".into()));
    client.event(Event::Connected);
    while rx.try_recv().is_ok() {}
    (client, rx)
}

fn drain_rpcs(rx: &mut UnboundedReceiver<Command>) -> Vec<(String, Value)> {
    std::iter::from_fn(|| rx.try_recv().ok())
        .filter_map(|cmd| match cmd {
            Command::Rpc { method, params, .. } => Some((method, params)),
            _ => None,
        })
        .collect()
}

fn fresh_live() -> LiveState {
    LiveState::new(GatewayPortalUpstream::offline().shared_client())
}

fn open_ws(
    cx: &mut gpui::TestAppContext,
    base: LoadedWorkspace,
    mode: ConnectionMode,
    cli: Option<Client>,
) -> gpui::WindowHandle<WingsWorkspace> {
    install_test_guards();
    let opts = RuntimeOptions::default();
    cx.update(|cx| {
        register_globals(cx, opts.clone(), None);
        if let Some(c) = cli {
            cx.set_global(ProtocolClientGlobal(c));
        }
    });
    cx.add_window(|_, cx| WingsWorkspace::from_loaded(base, mode, opts, cx))
}

#[test]
fn merge_dedupes_delegate_rows_with_live_subagents_and_tracks_changes() {
    install_test_guards();
    let mut chat = Chat::default();
    let mut r0 = sample_delegate_row("call-1:0", "Audit auth", DelegateRowStatus::Running);
    r0.started_at_ms = Some(10_000);
    let mut r1 = sample_delegate_row("call-1:1", "Check tests", DelegateRowStatus::Dispatched);
    r1.delegation_id = Some("del-1".into());
    push_tool(
        &mut chat,
        "delegate_task",
        "call-1",
        true,
        vec![r0, r1],
        None,
        false,
    );

    let mut messages = project_rows(&chat.rows, 20);
    let mut sub_by_id = sample_subagent(
        "delegate-tool:call-1:0",
        "Audit auth",
        SubagentStatus::Running,
    );
    sub_by_id.started_at_ms = 10_000;
    sub_by_id.session_id = Some("  sess-a  ".into());
    let mut sub_by_del = sample_subagent("sa-2", "Check tests", SubagentStatus::Running);
    sub_by_del.delegation_id = Some("del-1-0".into());
    sub_by_del.task_index = 1;
    sub_by_del.started_at_ms = 11_000;
    sub_by_del.stream = vec!["Running cargo test".into()];
    let dup_goal = sample_subagent("sa-dup", "Audit auth", SubagentStatus::Running);
    let live = vec![sub_by_id, sub_by_del, dup_goal];

    assert!(
        merge_tab_delegate_rows(
            &chat.rows,
            (&live, &DelegationHistory::default()),
            &mut messages,
            13_400
        )
        .is_some()
    );
    let item = &messages[0].tool_calls[0];
    assert_eq!(item.id, "call-1");
    assert_eq!(item.tool_call_id, "call-1");
    assert_eq!(item.delegate_rows.len(), 2);
    assert_eq!(item.delegate_rows[0].id, "delegate-tool:call-1:0");
    assert_eq!(item.delegate_rows[0].session_id.as_deref(), Some("sess-a"));
    assert_eq!(item.delegate_rows[0].status, DelegateCardStatus::Running);
    assert_eq!(item.delegate_rows[0].elapsed_secs, Some(3));
    assert_eq!(item.delegate_rows[1].id, "sa-2");
    assert_eq!(item.delegate_rows[1].elapsed_secs, Some(2));
    assert_eq!(item.delegate_rows[1].activity, vec!["Running cargo test"]);

    // Within the same whole second: no change reported.
    assert!(
        merge_tab_delegate_rows(
            &chat.rows,
            (&live, &DelegationHistory::default()),
            &mut messages,
            13_900
        )
        .is_none()
    );
    // Advancing past the next second updates elapsed_secs and reports change.
    assert!(
        merge_tab_delegate_rows(
            &chat.rows,
            (&live, &DelegationHistory::default()),
            &mut messages,
            14_000
        )
        .is_some()
    );
    assert_eq!(
        messages[0].tool_calls[0].delegate_rows[0].elapsed_secs,
        Some(4)
    );
    assert_eq!(
        messages[0].tool_calls[0].delegate_rows[1].elapsed_secs,
        Some(3)
    );
}

#[test]
fn a_failed_or_unanswered_call_still_lists_its_tasks() {
    install_test_guards();
    let mut chat = Chat::default();
    let goal = "Inspect logs";
    let base = || {
        vec![sample_delegate_row(
            "x:0",
            goal,
            DelegateRowStatus::Dispatched,
        )]
    };

    // 0: explicit is_error
    push_tool(
        &mut chat,
        "delegate_task",
        "c-err",
        false,
        base(),
        Some(r#"{"status":"dispatched"}"#),
        true,
    );
    // 1: envelope error body (is_error = false)
    push_tool(
        &mut chat,
        "delegate_task",
        "c-body",
        false,
        base(),
        Some(r#"{"error":"rejected"}"#),
        false,
    );
    // 2: stringified envelope error body
    push_tool(
        &mut chat,
        "delegate_task",
        "c-str",
        false,
        base(),
        Some(r#""{\"status\":\"failed\"}""#),
        false,
    );
    // 3: settled without result (None)
    push_tool(
        &mut chat,
        "delegate_task",
        "c-none",
        false,
        base(),
        None,
        false,
    );
    // 4: settled without result (null / blank)
    push_tool(
        &mut chat,
        "delegate_task",
        "c-null",
        false,
        base(),
        Some("null"),
        false,
    );
    push_tool(
        &mut chat,
        "delegate_task",
        "c-blank",
        false,
        base(),
        Some("   "),
        false,
    );
    // 6: settled batch with a single failed child stays a delegate card
    let mut failed_child = sample_delegate_row("c-child:0", "Subtask", DelegateRowStatus::Failed);
    failed_child.delegation_id = Some("del-child".into());
    push_tool(
        &mut chat,
        "delegate_task",
        "c-child",
        false,
        vec![failed_child],
        Some(
            r#"{"delegation_id":"del-child","results":[{"status":"failed","error":"child boom"}]}"#,
        ),
        false,
    );
    // 7: sibling retry that is still running gets the live subagent
    push_tool(
        &mut chat,
        "delegate_task",
        "c-retry",
        true,
        vec![sample_delegate_row(
            "c-retry:0",
            goal,
            DelegateRowStatus::Running,
        )],
        None,
        false,
    );
    // 8: non-delegate tool stays untouched
    push_tool(
        &mut chat,
        "read_file",
        "c-read",
        false,
        vec![],
        Some(r#"{"content":"ok"}"#),
        false,
    );

    let mut retry_live = sample_subagent("sa-live", goal, SubagentStatus::Running);
    retry_live.delegation_id = Some("del-retry".into());
    let live = vec![retry_live];
    let mut messages = project_rows(&chat.rows, 20);
    assert!(
        merge_tab_delegate_rows(
            &chat.rows,
            (&live, &DelegationHistory::default()),
            &mut messages,
            15_000
        )
        .is_some()
    );

    let tools = &messages[0].tool_calls;
    // Desktop lists the tasks of a call that failed or never answered, too.
    for (idx, tool) in tools.iter().enumerate().take(6) {
        let goals: Vec<_> = tool.delegate_rows.iter().map(|r| r.goal.as_str()).collect();
        assert_eq!(goals, [goal], "idx={idx}");
    }
    assert_eq!(tools[6].delegate_rows.len(), 1);
    assert_eq!(tools[6].delegate_rows[0].status, DelegateCardStatus::Failed);
    assert_eq!(tools[7].delegate_rows.len(), 1);
    assert_eq!(tools[7].delegate_rows[0].id, "sa-live");
    assert!(tools[8].delegate_rows.is_empty());

    // The tasks stay when the call later turns out to have failed.
    chat.rows[7].tool.as_mut().unwrap().is_error = true;
    chat.rows[7].streaming = false;
    merge_tab_delegate_rows(
        &chat.rows,
        (&live, &DelegationHistory::default()),
        &mut messages,
        16_000,
    );
    assert_eq!(messages[0].tool_calls[7].delegate_rows.len(), 1);
}

#[test]
fn a_refused_task_reaches_its_card_with_the_reason() {
    install_test_guards();
    let args = json!({ "tasks": [{ "goal": "Audit auth" }, { "goal": "Check tests" }] });
    let handle = json!({
        "status": "dispatched",
        "delegation_id": "del-1",
        "goals": ["Audit auth", "Check tests"],
        "refused": [{ "task_index": 1, "status": "error", "error": "no route" }],
    });
    let mut chat = Chat::default();
    for (id, result) in [("c-one", handle), ("c-all", json!({ "error": "full" }))] {
        let rows = delegate_rows_from_call(Some(&args), Some(&result), true, id);
        let result = result.to_string();
        push_tool(
            &mut chat,
            "delegate_task",
            id,
            false,
            rows,
            Some(&result),
            false,
        );
    }
    // A child of the same goal is not the refused task's.
    let mut child = sample_subagent("sa-9", "Check tests", SubagentStatus::Running);
    child.delegation_id = Some("del-1".into());
    child.task_index = 1;
    let mut messages = project_rows(&chat.rows, 20);
    let children = (&[child][..], &DelegationHistory::default());
    merge_tab_delegate_rows(&chat.rows, children, &mut messages, 15_000).expect("a change");
    let rows = messages[0].tool_calls.iter().flat_map(|t| &t.delegate_rows);
    let seen: Vec<_> = rows
        .map(|r| (r.refused, r.status, r.activity.join(" "), r.elapsed_secs))
        .collect();
    use DelegateCardStatus::{Dispatched, Failed, Interrupted};
    let want = [
        (false, Dispatched, String::new(), None),
        (true, Failed, "no route".to_owned(), None),
        (true, Interrupted, "full".to_owned(), None),
        (true, Interrupted, "full".to_owned(), None),
    ];
    assert_eq!(seen, want);
}

#[test]
fn clock_skew_clamps_elapsed_secs_to_zero_without_underflow() {
    install_test_guards();
    assert_eq!(elapsed_secs_since(1_000, 5_000), 0);
    assert_eq!(elapsed_secs_since(0, 5_000), 0);
    assert_eq!(elapsed_secs_since(i64::MIN, i64::MAX), 0);
    assert_eq!(elapsed_secs_since(12_999, 10_000), 2);

    let mut chat = Chat::default();
    let mut skewed = sample_delegate_row("s:0", "Skewed", DelegateRowStatus::Running);
    skewed.started_at_ms = Some(50_000);
    let mut unset = sample_delegate_row("s:1", "Unset", DelegateRowStatus::Queued);
    unset.started_at_ms = Some(0);
    let mut done = sample_delegate_row("s:2", "Done", DelegateRowStatus::Completed);
    done.duration_ms = Some(4_200);
    done.started_at_ms = Some(10_000);
    push_tool(
        &mut chat,
        "delegate_task",
        "c-skew",
        true,
        vec![skewed, unset, done],
        None,
        false,
    );

    let mut messages = project_rows(&chat.rows, 20);
    assert!(
        merge_tab_delegate_rows(
            &chat.rows,
            (&[], &DelegationHistory::default()),
            &mut messages,
            10_000
        )
        .is_some()
    );
    let rows = &messages[0].tool_calls[0].delegate_rows;
    assert_eq!(rows[0].elapsed_secs, Some(0));
    assert_eq!(rows[1].elapsed_secs, None);
    assert_eq!(rows[2].elapsed_secs, None);
    assert_eq!(rows[2].duration_ms, Some(4_200));
}

#[test]
fn ensures_unique_non_empty_tool_ids_for_blank_and_duplicate_calls() {
    install_test_guards();
    let mut chat = Chat::default();
    for goal in ["A", "B", "C", "D", "E"] {
        push_tool(
            &mut chat,
            "delegate_task",
            "",
            true,
            vec![sample_delegate_row("", goal, DelegateRowStatus::Running)],
            None,
            false,
        );
    }
    push_tool(&mut chat, "read_file", "shared", false, vec![], None, false);

    let mut messages = vec![TranscriptMessage {
        id: "m0".into(),
        role: MessageRole::Assistant,
        tool_calls: vec![
            ToolCallItem {
                id: String::new(),
                name: "delegate_task".into(),
                ..Default::default()
            },
            ToolCallItem {
                id: "   ".into(),
                name: "delegate_task".into(),
                ..Default::default()
            },
            ToolCallItem {
                id: "dup".into(),
                name: "delegate_task".into(),
                ..Default::default()
            },
            ToolCallItem {
                id: "dup".into(),
                name: "delegate_task".into(),
                ..Default::default()
            },
            ToolCallItem {
                id: "shared".into(),
                name: "delegate_task".into(),
                ..Default::default()
            },
            ToolCallItem {
                id: "shared".into(),
                tool_call_id: "shared".into(),
                name: "read_file".into(),
                ..Default::default()
            },
        ],
        ..Default::default()
    }];

    assert!(
        merge_tab_delegate_rows(
            &chat.rows,
            (&[], &DelegationHistory::default()),
            &mut messages,
            12_000
        )
        .is_some()
    );
    let ids: Vec<String> = messages[0]
        .tool_calls
        .iter()
        .map(|t| t.id.clone())
        .collect();
    assert!(ids.iter().all(|id| !id.trim().is_empty()));
    let unique: HashSet<&str> = ids.iter().map(String::as_str).collect();
    assert_eq!(unique.len(), ids.len(), "duplicate IDs: {ids:?}");
    assert_eq!(ids[0], "0:0");
    assert_eq!(ids[1], "0:1");
    assert_eq!(ids[5], "shared");

    // Re-running with the same inputs is idempotent.
    assert!(
        merge_tab_delegate_rows(
            &chat.rows,
            (&[], &DelegationHistory::default()),
            &mut messages,
            12_000
        )
        .is_none()
    );
    let ids_after: Vec<String> = messages[0]
        .tool_calls
        .iter()
        .map(|t| t.id.clone())
        .collect();
    assert_eq!(ids_after, ids);
}

#[test]
fn project_client_merges_delegate_rows_when_only_subagents_change() {
    install_test_guards();
    let (mut client, _rx) = online_client("default");
    client.tabs[0].chat.id = "sess-1".into();
    push_tool(
        &mut client.tabs[0].chat,
        "delegate_task",
        "call-live",
        true,
        vec![sample_delegate_row(
            "call-live:0",
            "Write docs",
            DelegateRowStatus::Running,
        )],
        None,
        false,
    );
    client.tabs[0].chat.timeline_revision = 1;
    let mut live = fresh_live();
    let mut ws = LoadedWorkspace::empty(None);
    let mut shell = ShellState::default();

    project_client(&client, &mut live, &mut ws, &mut shell);
    assert_eq!(
        ws.transcript.messages[0].tool_calls[0].delegate_rows.len(),
        1
    );
    assert_eq!(
        ws.transcript.messages[0].tool_calls[0].delegate_rows[0].session_id,
        None
    );

    // Mutate only subagents (timeline_revision stays 1 so project_active_tab returns early).
    let mut prog = sample_subagent("sa-9", "Write docs", SubagentStatus::Running);
    prog.session_id = Some("child-9".into());
    client.tabs[0].chat.subagents.push(prog);
    client.tabs[0].chat.subagent_rev = 2;

    project_client(&client, &mut live, &mut ws, &mut shell);
    let row = &ws.transcript.messages[0].tool_calls[0].delegate_rows[0];
    assert_eq!(row.id, "sa-9");
    assert_eq!(row.session_id.as_deref(), Some("child-9"));
}

#[test]
fn tick_interval_and_active_delegate_refresh_avoid_duplicate_polling() {
    install_test_guards();
    let shell = ShellState::default();
    let mut ws = LoadedWorkspace::empty(None);
    ws.transcript.busy = false;
    ws.composer.subagents.expanded = false;
    assert_eq!(tick_interval(&shell, &ws), Duration::from_secs(5));

    let (mut client, mut rx) = online_client("default");
    client.tabs[0].chat.id = "sess-1".into();
    push_tool(
        &mut client.tabs[0].chat,
        "delegate_task",
        "call-1",
        true,
        vec![sample_delegate_row(
            "call-1:0",
            "Scan",
            DelegateRowStatus::Running,
        )],
        None,
        false,
    );
    assert!(has_active_delegate_call(&client.tabs[0]));
    ws.transcript.messages = project_rows(client.tabs[0].rows(), 20).into();
    merge_tab_delegate_rows(
        client.tabs[0].rows(),
        (&[], &DelegationHistory::default()),
        &mut ws.transcript.messages,
        12_000,
    );
    assert_eq!(tick_interval(&shell, &ws), Duration::from_secs(1));

    let t0 = Instant::now();
    let mut stamp = None;
    assert!(!maybe_refresh_active_delegate(
        &mut client,
        1,
        &mut stamp,
        t0
    ));
    assert!(drain_rpcs(&mut rx).is_empty());
    assert!(!maybe_refresh_active_delegate(
        &mut client,
        1,
        &mut stamp,
        t0 + Duration::from_secs(4)
    ));
    assert!(maybe_refresh_active_delegate(
        &mut client,
        1,
        &mut stamp,
        t0 + SUBAGENT_LIST_POLL
    ));
    assert_eq!(
        drain_rpcs(&mut rx),
        vec![(
            "subagent.list".into(),
            json!({"session_id": "sess-1", "profile": "default"})
        )]
    );

    // Once a live subagent exists, QA-10 L5 owns polling and the fallback clears.
    client.tabs[0]
        .chat
        .subagents
        .push(sample_subagent("sa-1", "Scan", SubagentStatus::Running));
    assert!(!maybe_refresh_active_delegate(
        &mut client,
        1,
        &mut stamp,
        t0 + SUBAGENT_LIST_POLL * 2
    ));
    assert!(stamp.is_none());

    // Settled rows drop back to the idle 5 s cadence.
    ws.transcript.messages[0].tool_calls[0].delegate_rows[0].status = DelegateCardStatus::Done;
    assert_eq!(tick_interval(&shell, &ws), Duration::from_secs(5));
}

#[test]
fn sanitize_session_id_rejects_empty_and_unsafe_inputs() {
    assert_eq!(sanitize_session_id("  sess-1_a:b  "), Some("sess-1_a:b"));
    let too_long = "x".repeat(257);
    for bad in [
        "",
        "   ",
        ".",
        "..",
        "a/b",
        "a\\b",
        "a b",
        "a\nb",
        "a\0b",
        too_long.as_str(),
    ] {
        assert_eq!(sanitize_session_id(bad), None, "bad={bad:?}");
    }
}

#[gpui::test]
fn open_session_opens_tab_when_valid_and_fails_closed_when_invalid_or_offline(
    cx: &mut gpui::TestAppContext,
) {
    // Fixture mode: opens trimmed valid IDs, ignores empty/unsafe IDs.
    let mut base = LoadedWorkspace::empty(None);
    let _ = base.create_new_chat(None);
    let fwin = open_ws(cx, base, ConnectionMode::Fixture, None);
    let mut fvcx = VisualTestContext::from_window(fwin.into(), cx);
    fwin.update(&mut fvcx, |ws, w, cx| {
        let initial = ws.shell.tabs.len();
        for bad in ["", "  ", "..", "a/b", "a\nb"] {
            ws.handle_transcript_action_in(TranscriptAction::OpenSession(bad.into()), w, cx);
        }
        assert_eq!(ws.shell.tabs.len(), initial);
        ws.handle_transcript_action_in(TranscriptAction::OpenSession("  child-1  ".into()), w, cx);
        assert_eq!(
            ws.shell.active_tab().map(|t| t.id.as_str()),
            Some("child-1")
        );
        ws.handle_transcript_action(TranscriptAction::OpenSession("child-2".into()), cx);
        assert_eq!(
            ws.shell.active_tab().map(|t| t.id.as_str()),
            Some("child-2")
        );
    })
    .expect("fixture window");

    // Live mode offline (no client, and disconnected client): fails closed with no tab/toast/RPC.
    let (mut client, mut rx) = online_client("default");
    client.phase = Phase::Lost;
    client.tabs[0].chat.id = "parent-1".into();
    let lwin = open_ws(
        cx,
        LoadedWorkspace::empty(None),
        ConnectionMode::Disconnected,
        None,
    );
    let mut lvcx = VisualTestContext::from_window(lwin.into(), cx);
    lwin.update(&mut lvcx, |ws, w, cx| {
        ws.connection_mode = ConnectionMode::Connected;
        ws.handle_transcript_action_in(TranscriptAction::OpenSession("child-off".into()), w, cx);
        assert!(ws.shell.tabs.is_empty());
        assert!(ws.shell.toasts.is_empty());

        ws.connection_mode = ConnectionMode::Disconnected;
        cx.set_global(ProtocolClientGlobal(client));
        ws.handle_transcript_action_in(TranscriptAction::OpenSession("child-off".into()), w, cx);
        assert_eq!(cx.global::<ProtocolClientGlobal>().0.tabs.len(), 1);
        assert!(ws.shell.toasts.is_empty());

        // Online: opens trimmed child session in a new tab and advances delegate elapsed via tick_at.
        cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
            g.0.phase = Phase::Online;
            push_tool(
                &mut g.0.tabs[0].chat,
                "delegate_task",
                "c1",
                true,
                vec![sample_delegate_row(
                    "c1:0",
                    "Work",
                    DelegateRowStatus::Running,
                )],
                None,
                false,
            );
        });
        ws.connection_mode = ConnectionMode::Connected;
        ws.live.last_phase = Some(Phase::Online);
        ws.workspace.transcript.messages =
            project_rows(cx.global::<ProtocolClientGlobal>().0.tabs[0].rows(), 20).into();
        assert!(!tick_at(ws, false, Instant::now(), 13_000, cx));
        assert!(tick_at(ws, true, Instant::now(), 14_000, cx));
        assert_eq!(
            ws.workspace.transcript.messages[0].tool_calls[0].delegate_rows[0].elapsed_secs,
            Some(4)
        );

        ws.handle_transcript_action_in(TranscriptAction::OpenSession("  child-ok  ".into()), w, cx);
        let tabs = &cx.global::<ProtocolClientGlobal>().0.tabs;
        assert_eq!(tabs.len(), 2);
        let opened = drain_rpcs(&mut rx);
        assert!(
            opened
                .iter()
                .any(|(_, p)| p.to_string().contains("child-ok")),
            "rpcs={opened:?}"
        );
    })
    .expect("live window");
}
