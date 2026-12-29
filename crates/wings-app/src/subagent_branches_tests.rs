//! When the branches beside the subagent rows are read, and what an answer redraws.

use std::time::{Duration, Instant};

use gpui::{BorrowAppContext as _, TestAppContext, VisualTestContext};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_protocol::api::{Command, Connection, Event};
use wings_protocol::core::subagents::{SubagentProgress, SubagentStatus};
use wings_protocol::core::{Client, Phase, Tab};
use wings_shell::model::NavDestination;

use crate::globals::ProtocolClientGlobal;
use crate::subagent_glue::tick_polls_at;
use crate::workspace::ConnectionMode;
use crate::{RuntimeOptions, WingsWorkspace, install_test_guards};

const GOAL: &str = "You are a read-only worker.\nscanId: scan_1\r\n\tattemptId: att_1";

fn child(id: &str) -> SubagentProgress {
    SubagentProgress {
        id: id.into(),
        parent_id: None,
        goal: GOAL.into(),
        session_id: None,
        delegation_id: None,
        model: None,
        status: SubagentStatus::Running,
        task_count: 1,
        task_index: 0,
        started_at_ms: 1_000,
        updated_at_ms: 1_000,
        duration_ms: None,
        summary: None,
        current_tool: None,
        stream: vec!["first\nsecond".into()],
    }
}

/// The `session.worktrees` calls sent since the last look.
fn asked(rx: &mut UnboundedReceiver<Command>) -> Vec<(u64, Value)> {
    let mut out = Vec::new();
    while let Ok(command) = rx.try_recv() {
        if let Command::Rpc { id, method, params } = command
            && method == "session.worktrees"
        {
            out.push((id, params));
        }
    }
    out
}

#[gpui::test]
fn branches_are_read_only_while_their_rows_show(cx: &mut TestAppContext) {
    install_test_guards();
    let (tx, mut rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.connect(Connection {
        url: "http://127.0.0.1:18655".into(),
        token: "test".into(),
        oauth: false,
        profile: "default".into(),
    });
    client.event(Event::Connecting("dial".into()));
    client.event(Event::Connected);
    let mut hidden = Tab::new(2);
    (hidden.chat.id, hidden.chat.stored) = ("sess-2".into(), "sess-2".into());
    hidden.chat.subagents = vec![child("sa-2")];
    client.tabs.push(hidden);
    let chat = &mut client.tabs[0].chat;
    (chat.id, chat.stored) = ("sess-1".into(), "sess-1".into());
    chat.subagents = vec![child("sa-1")];
    cx.update(|cx| cx.set_global(ProtocolClientGlobal(client)));
    let win = cx.add_window(|w, cx| {
        let mut ws = WingsWorkspace::new_for_options(RuntimeOptions::default(), w, cx);
        ws.connection_mode = ConnectionMode::Connected;
        ws.live.last_phase = Some(Phase::Online);
        ws
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    let start = Instant::now();
    let _ = asked(&mut rx);
    win.update(&mut vcx, |ws, _, cx| {
        ws.project_client_now(cx);
        let mut sec = 0;
        let mut tick = |ws: &mut WingsWorkspace, visible: bool, cx: &mut gpui::Context<_>| {
            sec += 1;
            let now = start + Duration::from_secs(sec);
            let _ = tick_polls_at(ws, visible, now, 60_000 + sec as i64 * 1_000, cx);
        };
        let open = |ws: &mut WingsWorkspace, on: bool| {
            ws.workspace.composer.status_drawer_open = true;
            ws.workspace.composer.subagents.expanded = on;
        };
        open(ws, false);
        tick(ws, true, cx);
        open(ws, true);
        tick(ws, false, cx);
        ws.shell.active_nav = NavDestination::Settings;
        tick(ws, true, cx);
        ws.shell.active_nav = NavDestination::Chats;
        ws.workspace.composer.status_drawer_open = false;
        tick(ws, true, cx);
        assert!(asked(&mut rx).is_empty(), "nothing shows the rows");

        open(ws, true);
        tick(ws, true, cx);
        let first = asked(&mut rx);
        assert_eq!(first.len(), 1);
        assert_eq!(
            first[0].1,
            json!({ "session_id": "sess-1", "profile": "default" })
        );
        let reply = |ws: &mut WingsWorkspace, id: u64, cx: &mut gpui::Context<_>| {
            let row = json!({ "path": "/work", "repo": "/work", "subagent_id": "sa-1", "branch": "main" });
            let result = Ok(json!({ "worktrees": [row] }));
            cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
                g.0.event(Event::Result { id, result });
            });
            ws.project_client_now(cx);
        };
        reply(ws, first[0].0, cx);
        let shown = ws.workspace.composer.subagents.clone();
        assert_eq!(shown.branches["sa-1"], "main");
        assert_eq!(shown.live[0].goal, GOAL, "the detail view keeps the text");

        for _ in 0..9 {
            tick(ws, true, cx);
        }
        assert!(asked(&mut rx).is_empty(), "ten seconds between reads");
        tick(ws, true, cx);
        let second = asked(&mut rx);
        assert_eq!(second.len(), 1);
        let before = ws.workspace.composer.clone();
        reply(ws, second[0].0, cx);
        let mut after = ws.workspace.composer.subagents.clone();
        after.now_ms = before.subagents.now_ms;
        assert_eq!(after, before.subagents, "the same answer changes nothing");

        cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
            g.0.tabs[0].chat.subagents[0].status = SubagentStatus::Completed;
        });
        for _ in 0..12 {
            tick(ws, true, cx);
        }
        assert!(asked(&mut rx).is_empty(), "no subagent works");
    })
    .expect("workspace");
}
