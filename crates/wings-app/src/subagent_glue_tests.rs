//! Deterministic unit and GPUI tests for `subagent_glue` polling, status-stack
//! projection, wait-row projection, tick cadence, and steer/interrupt routing.

use std::time::{Duration, Instant};

use gpui::{BorrowAppContext, VisualTestContext};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_composer::model::{ComposerAction, ComposerState};
use wings_composer::{ReplyTo, ReplyToAuthor, SubagentAction, SubagentStackState};
use wings_protocol::api::{Command, Connection, Event};
use wings_protocol::core::status_stack::{ROSTER_POLL, StatusStack};
use wings_protocol::core::subagents::{
    LiveWorkEntry, RosterTask, SubagentControlFeedback, SubagentControlKind, SubagentControlStatus,
    SubagentProgress, SubagentStatus, SubagentTail,
};
use wings_protocol::core::{Client, Model, Phase, Tab};
use wings_shell::model::{NavDestination, ShellState};
use wings_transcript::{WaitPhaseKind, WaitRowModel};

use crate::fixture_loader::LoadedWorkspace;
use crate::globals::ProtocolClientGlobal;
use crate::live_client::LiveState;
use crate::live_project::live_project_glue::status_tick_interval_for;
use crate::live_project::project_client;
use crate::status_stack_glue::{has_dock, status_stack_has_items};
use crate::subagent_glue::{
    DRAFTING_REVEAL_DELAY, SUBAGENT_LIST_POLL, SUBAGENT_TAIL_POLL, SubagentPollState, handle_at,
    on_client_connected, on_client_focus, on_window_focus_at, project_wait_row_at,
    sync_client_hydration, tick_client_polls, tick_polls_at,
};
use crate::upstream::GatewayPortalUpstream;
use crate::workspace::ConnectionMode;
use crate::{RuntimeOptions, WingsWorkspace, install_test_guards};

type Rpc = (u64, String, Value);
type Rx = UnboundedReceiver<Command>;

const fn s(n: u64) -> Duration {
    Duration::from_secs(n)
}
const fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

fn conn(profile: &str, tag: &str) -> Connection {
    Connection {
        url: "http://127.0.0.1:18655".into(),
        token: ["test", "tok", tag].join("-"),
        oauth: false,
        profile: profile.into(),
    }
}

fn online_client(profile: &str) -> (Client, Rx) {
    let (tx, mut rx) = unbounded_channel();
    let mut c = Client::new(tx);
    c.connect(conn(profile, "sub"));
    c.event(Event::Connecting("dial".into()));
    c.event(Event::Connected);
    while rx.try_recv().is_ok() {}
    (c, rx)
}

fn drain(rx: &mut Rx) -> Vec<Rpc> {
    let mut out = Vec::new();
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { id, method, params } = cmd
            && method != "session.control.read"
        {
            out.push((id, method, params));
        }
    }
    out
}

fn names(rpcs: &[Rpc]) -> Vec<&str> {
    rpcs.iter().map(|(_, m, _)| m.as_str()).collect()
}

fn sub(id: &str, status: SubagentStatus, goal: &str) -> SubagentProgress {
    SubagentProgress {
        id: id.into(),
        parent_id: None,
        goal: goal.into(),
        session_id: Some("sess-1".into()),
        delegation_id: Some("del-1".into()),
        model: Some("openai/gpt-5".into()),
        status,
        task_count: 1,
        task_index: 0,
        started_at_ms: 1_000,
        updated_at_ms: 2_000,
        duration_ms: None,
        summary: None,
        current_tool: None,
        stream: vec!["working".into()],
    }
}

fn reply_ok(c: &mut Client, slot: Option<u64>, id: u64, body: Value) {
    let ev = Event::Result {
        id,
        result: Ok(body),
    };
    c.event(match slot {
        Some(slot) => Event::Agent {
            slot,
            event: Box::new(ev),
        },
        None => ev,
    });
}

fn reply_all(c: &mut Client, rpcs: &[Rpc]) {
    for (id, method, _) in rpcs {
        let body = match method.as_str() {
            "subagent.list" => json!({"subagents": [], "delegations": []}),
            "subagent.roster" => json!({"sessions": []}),
            "subagent.tail" => json!({"available": true, "text": "line", "truncated": false}),
            _ => continue,
        };
        reply_ok(c, None, *id, body);
    }
}

#[test]
fn roster_poll_fires_for_all_socket_profiles_at_10s_and_on_connect_and_focus() {
    install_test_guards();
    let (tx, mut rx) = unbounded_channel();
    let mut c = Client::new(tx);
    c.connect(conn("default", "multi"));
    c.event(Event::Connecting("dial".into()));
    c.event(Event::Connected);
    let pid = drain(&mut rx)
        .into_iter()
        .find_map(|(id, m, _)| (m == "profiles.list").then_some(id))
        .expect("profiles.list");
    let profiles = json!([
        {"name": "default", "last_session": null, "canonical_session": null, "worker_session": null},
        {"name": "alpha", "last_session": null, "canonical_session": null, "worker_session": null}
    ]);
    reply_ok(&mut c, None, pid, json!({"profiles": profiles}));
    assert!(c.new_agent_tab("alpha"));
    let (slot, mut arx) = std::iter::from_fn(|| rx.try_recv().ok())
        .find_map(|cmd| match cmd {
            Command::Fork { slot, commands } => Some((slot, commands)),
            _ => None,
        })
        .expect("fork alpha");
    let ag = |e| Event::Agent {
        slot,
        event: Box::new(e),
    };
    c.event(ag(Event::Connecting("dial".into())));
    c.event(ag(Event::Connected));
    let _ = (drain(&mut rx), drain(&mut arx));

    let (mut p, t0) = (SubagentPollState::default(), Instant::now());
    on_client_connected(&mut c, &mut p, true, t0);
    let (rd, ra) = (drain(&mut rx), drain(&mut arx));
    assert_eq!(names(&rd), vec!["subagent.roster"]);
    assert_eq!(names(&ra), vec!["subagent.roster"]);
    reply_ok(&mut c, None, rd[0].0, json!({"sessions": []}));
    reply_ok(&mut c, Some(slot), ra[0].0, json!({"sessions": []}));

    // Before 10 s or while hidden: nothing fires.
    let before = t0 + ROSTER_POLL - ms(1);
    tick_client_polls(&mut c, &mut p, true, true, None, before);
    tick_client_polls(&mut c, &mut p, false, false, None, t0 + ROSTER_POLL);
    assert!(drain(&mut rx).is_empty() && drain(&mut arx).is_empty());

    // Visible at 10 s: fires for both profiles.
    tick_client_polls(&mut c, &mut p, true, true, None, t0 + ROSTER_POLL);
    let (rd2, ra2) = (drain(&mut rx), drain(&mut arx));
    assert_eq!(names(&rd2), vec!["subagent.roster"]);
    assert_eq!(names(&ra2), vec!["subagent.roster"]);
    reply_ok(&mut c, None, rd2[0].0, json!({"sessions": []}));
    reply_ok(&mut c, Some(slot), ra2[0].0, json!({"sessions": []}));

    // Focus is not a reason to download again (RELOAD-RULES.md Rule 5).
    let vid = c.tabs[c.selected].view_id;
    c.tabs[c.selected].chat.id = "sess-alpha".into();
    c.tabs[c.selected].chat.subagent_list_failures = 3;
    on_client_focus(&mut c, &mut p, true, t0 + ROSTER_POLL + s(1));
    assert!(drain(&mut rx).is_empty());
    assert!(drain(&mut arx).is_empty());
    assert_eq!(c.index_of(vid).expect("tab"), c.selected);
}

#[test]
fn runstate_dirty_drains_immediately_and_clears_only_after_send() {
    install_test_guards();
    let (mut c, mut rx) = online_client("default");
    (c.tabs[0].chat.id, c.tabs[0].chat.stored) = ("sess-1".into(), "sess-1".into());
    let (vid, mut p, t0) = (
        c.tabs[0].view_id,
        SubagentPollState::default(),
        Instant::now(),
    );

    on_client_connected(&mut c, &mut p, true, t0);
    let init = drain(&mut rx);
    assert_eq!(names(&init), vec!["subagent.roster", "subagent.list"]);
    let body = json!({"sessions": [{"session_id": "sess-1", "subagents": 2}]});
    reply_ok(&mut c, None, init[0].0, body);
    assert!(c.runstate_dirty(vid));

    // In-flight subagent.list blocks duplicate; runstate_dirty stays set.
    sync_client_hydration(&mut c, &mut p, true, t0 + ms(50));
    assert!(drain(&mut rx).is_empty() && c.runstate_dirty(vid));

    // Hidden pane after reply still keeps runstate_dirty set.
    reply_ok(
        &mut c,
        None,
        init[1].0,
        json!({"subagents": [], "delegations": []}),
    );
    sync_client_hydration(&mut c, &mut p, false, t0 + ms(100));
    assert!(drain(&mut rx).is_empty() && c.runstate_dirty(vid));

    // Visible pane drains immediately and clears flag after send.
    sync_client_hydration(&mut c, &mut p, true, t0 + ms(150));
    assert_eq!(names(&drain(&mut rx)), vec!["subagent.list"]);
    assert!(!c.runstate_dirty(vid));

    // Failure latch >= 3 and offline phase both leave runstate_dirty set.
    c.tabs[0].runstate_dirty = true;
    c.tabs[0].chat.subagent_list_failures = 3;
    sync_client_hydration(&mut c, &mut p, true, t0 + s(1));
    assert!(drain(&mut rx).is_empty() && c.runstate_dirty(vid));

    c.tabs[0].chat.subagent_list_failures = 0;
    c.phase = Phase::Lost;
    sync_client_hydration(&mut c, &mut p, true, t0 + s(2));
    assert!(drain(&mut rx).is_empty() && c.runstate_dirty(vid));
}

#[test]
fn list_poll_5s_and_tail_poll_2s_respect_liveness_selection_and_visibility() {
    install_test_guards();
    let (mut c, mut rx) = online_client("default");
    (c.tabs[0].chat.id, c.tabs[0].chat.stored) = ("sess-1".into(), "sess-1".into());
    let (mut p, t0) = (SubagentPollState::default(), Instant::now());
    let step = |c: &mut Client, p: &mut SubagentPollState, vis, sel, t| {
        tick_client_polls(c, p, false, vis, sel, t);
    };

    on_client_connected(&mut c, &mut p, true, t0);
    let init = drain(&mut rx);
    assert_eq!(names(&init), vec!["subagent.roster", "subagent.list"]);
    reply_all(&mut c, &init);

    // Idle tab does not poll at 5 s.
    let t1 = t0 + SUBAGENT_LIST_POLL;
    step(&mut c, &mut p, true, None, t1);
    assert!(drain(&mut rx).is_empty());

    // Seeded tab arms and polls strictly at +5 s.
    c.live_work_roster.insert(
        "sess-1".into(),
        LiveWorkEntry {
            subagents: 1,
            background: 0,
            tasks: Vec::new(),
        },
    );
    step(&mut c, &mut p, true, None, t1);
    step(&mut c, &mut p, true, None, t1 + SUBAGENT_LIST_POLL - ms(1));
    assert!(drain(&mut rx).is_empty());
    let t2 = t1 + SUBAGENT_LIST_POLL;
    step(&mut c, &mut p, true, None, t2);
    let seeded = drain(&mut rx);
    assert_eq!(names(&seeded), vec!["subagent.list"]);
    reply_all(&mut c, &seeded);

    // Live subagent: 2 s tail poll runs only while selected; 5 s list poll stays armed.
    c.live_work_roster.clear();
    c.tabs[0].chat.subagents = vec![sub("sa-1", SubagentStatus::Running, "Work")];
    step(&mut c, &mut p, true, None, t2 + SUBAGENT_TAIL_POLL);
    assert!(drain(&mut rx).is_empty());

    let tt = t2 + SUBAGENT_TAIL_POLL;
    step(&mut c, &mut p, true, Some("sa-1"), tt);
    let tf1 = drain(&mut rx);
    assert_eq!(names(&tf1), vec!["subagent.tail"]);
    assert_eq!(tf1[0].2["subagent_id"], "sa-1");
    reply_all(&mut c, &tf1);

    step(
        &mut c,
        &mut p,
        true,
        Some("sa-1"),
        tt + SUBAGENT_TAIL_POLL - ms(1),
    );
    assert!(drain(&mut rx).is_empty());
    step(&mut c, &mut p, true, Some("sa-1"), tt + SUBAGENT_TAIL_POLL);
    let tf2 = drain(&mut rx);
    assert_eq!(names(&tf2), vec!["subagent.tail"]);
    reply_all(&mut c, &tf2);

    let t3 = t2 + SUBAGENT_LIST_POLL;
    step(&mut c, &mut p, true, None, t3);
    let live = drain(&mut rx);
    assert_eq!(names(&live), vec!["subagent.list"]);
    reply_all(&mut c, &live);

    // Hidden pane stops both list and tail polling.
    let t4 = t3 + SUBAGENT_LIST_POLL;
    step(&mut c, &mut p, false, Some("sa-1"), t4);
    assert!(drain(&mut rx).is_empty());

    // Completed subagent: one-shot reveal hydrate only; no follow-up list or tail polls.
    c.tabs[0].chat.subagents = vec![sub("sa-1", SubagentStatus::Completed, "Done")];
    step(&mut c, &mut p, true, Some("sa-1"), t4);
    let rev = drain(&mut rx);
    assert_eq!(names(&rev), vec!["subagent.list"]);
    reply_all(&mut c, &rev);
    step(&mut c, &mut p, true, Some("sa-1"), t4 + SUBAGENT_LIST_POLL);
    assert!(drain(&mut rx).is_empty());

    // Tab switch emits one-shot subagent.list for the new tab.
    let mut tab2 = Tab::new(2);
    tab2.chat.id = "sess-2".into();
    c.tabs.push(tab2);
    c.selected = 1;
    sync_client_hydration(&mut c, &mut p, true, t4 + SUBAGENT_LIST_POLL);
    let sw = drain(&mut rx);
    assert_eq!(names(&sw), vec!["subagent.list"]);
    assert_eq!(sw[0].2["session_id"], "sess-2");
}

#[test]
fn projection_preserves_ui_state_per_tab_clears_on_switch_or_offline_and_updates_dock() {
    install_test_guards();
    let (mut c, _rx) = online_client("default");
    (c.tabs[0].chat.id, c.tabs[0].chat.stored) = ("sess-1".into(), "sess-1".into());
    c.tabs[0].chat.subagents = vec![sub("sa-1", SubagentStatus::Running, "Research")];
    let sc = &mut c.tabs[0].chat.subagent_controls;
    sc.feedback.insert(
        "sa-1".into(),
        SubagentControlFeedback {
            kind: SubagentControlKind::Steer,
            status: SubagentControlStatus::Queued,
            pending: false,
            failed: false,
            detail: None,
        },
    );
    sc.tails.insert(
        "sa-1".into(),
        SubagentTail {
            available: true,
            text: "tail output".into(),
            truncated: false,
        },
    );
    sc.tail_errors.insert("sa-e".into(), "timeout".into());
    sc.details.entry("sa-1".into()).or_default().tool_count = Some(7);
    c.live_work_roster.insert(
        "sess-1".into(),
        LiveWorkEntry {
            subagents: 3,
            background: 0,
            tasks: vec![RosterTask {
                id: "sa-1".into(),
                goal: "Seeded".into(),
                status: SubagentStatus::Queued,
                started_at_ms: 500,
            }],
        },
    );
    let mut tab1 = Tab::new(2);
    tab1.chat.id = "sess-2".into();
    c.tabs.push(tab1);

    let up = GatewayPortalUpstream::offline();
    let mut live = LiveState::new(up.shared_client());
    let (mut ws, mut sh) = (LoadedWorkspace::empty(None), ShellState::default());

    project_client(&c, &mut live, &mut ws, &mut sh);
    let sa = &ws.composer.subagents;
    assert_eq!(
        (sa.live.len(), sa.seed_count, sa.seed_tasks.len()),
        (1, 3, 1)
    );
    assert_eq!(sa.tails["sa-1"].text, "tail output");
    assert!(sa.feedback.contains_key("sa-1") && sa.has_runtime);
    assert_eq!(sa.details["sa-1"].tool_count, Some(7));
    assert_eq!(sa.tail_errors["sa-e"], "timeout");
    assert!(ws.composer.show_status_grip && has_dock(&ws.composer));
    assert!(status_stack_has_items(&StatusStack::default(), 0, 1, false));
    assert!(!status_stack_has_items(
        &StatusStack::default(),
        0,
        0,
        false
    ));

    // Same tab identity preserves expanded, selected_id, and drafts.
    ws.composer.subagents.expanded = true;
    ws.composer.subagents.selected_id = Some("sa-1".into());
    ws.composer
        .subagents
        .drafts
        .insert("sa-1".into(), "focus".into());
    project_client(&c, &mut live, &mut ws, &mut sh);
    assert!(ws.composer.subagents.expanded);
    assert_eq!(ws.composer.subagents.selected_id.as_deref(), Some("sa-1"));
    assert_eq!(ws.composer.subagents.drafts["sa-1"], "focus");

    // Tab switch clears composer.subagents and resets expanded/selected_id/drafts.
    c.selected = 1;
    project_client(&c, &mut live, &mut ws, &mut sh);
    let expected_empty = SubagentStackState {
        has_runtime: true,
        ..SubagentStackState::default()
    };
    assert_eq!(ws.composer.subagents, expected_empty);
    assert!(!ws.composer.show_status_grip);

    c.selected = 0;
    project_client(&c, &mut live, &mut ws, &mut sh);
    let sa = &ws.composer.subagents;
    assert!(sa.live.len() == 1 && !sa.expanded && sa.selected_id.is_none() && sa.drafts.is_empty());

    // Dropping to Phase::Lost or Phase::Connecting clears and resets selection/drafts.
    for offline in [Phase::Lost, Phase::Connecting] {
        ws.composer.subagents.expanded = true;
        ws.composer.subagents.selected_id = Some("sa-1".into());
        ws.composer
            .subagents
            .drafts
            .insert("sa-1".into(), "draft".into());
        c.phase = offline;
        project_client(&c, &mut live, &mut ws, &mut sh);
        assert_eq!(ws.composer.subagents, SubagentStackState::default());
        assert!(!ws.composer.show_status_grip);
        c.phase = Phase::Online;
        project_client(&c, &mut live, &mut ws, &mut sh);
        assert!(ws.composer.subagents.selected_id.is_none());
        assert!(ws.composer.subagents.drafts.is_empty());
    }

    // Empty tabs clear composer.subagents and transcript.wait.
    c.tabs.clear();
    project_client(&c, &mut live, &mut ws, &mut sh);
    assert_eq!(ws.composer.subagents, SubagentStackState::default());
    assert_eq!(ws.transcript.wait, WaitRowModel::default());

    // Seed-only subagents and pending_reply enable has_dock even with grip false.
    let mut seeded = ComposerState::default();
    seeded.subagents.seed_count = 2;
    assert!(has_dock(&seeded));
    let reply = ReplyTo {
        author: ReplyToAuthor::User,
        excerpt: "quote".into(),
        message_id: Some("m1".into()),
        row_id: Some(7),
    };
    let with_reply = ComposerState::default().with_pending_reply(Some(reply));
    assert!(has_dock(&with_reply));
}

#[test]
fn wait_row_projection_and_status_tick_interval_match_turn_and_subagent_state() {
    install_test_guards();
    let (mut c, _rx) = online_client("default");
    c.default_model = Model {
        provider: "anthropic".into(),
        model: "anthropic/claude-opus-4-6-900k".into(),
    };
    let (mut p, mut out) = (SubagentPollState::default(), WaitRowModel::default());
    project_wait_row_at(&c, &c.tabs[0], &mut p, &mut out, Instant::now());
    assert_eq!(out, WaitRowModel::default());

    c.tabs[0].chat.begin("Hello".into(), "sub-1".into());
    let started = c.tabs[0].chat.turn_started().expect("turn_started");
    project_wait_row_at(&c, &c.tabs[0], &mut p, &mut out, started + s(17));
    assert_eq!(out.kind, WaitPhaseKind::Ttft);
    assert_eq!(out.elapsed_s, 17);
    assert_eq!(out.model_display.as_deref(), Some("Opus 4.6"));
    assert!(!out.compacting && out.drafting_verb.is_none() && out.provider_wait.is_none());

    // Drafting tool suppressed < 200 ms, revealed >= 200 ms.
    let ev = json!({"type": "tool.generating", "payload": {"name": "read_file"}});
    c.tabs[0].chat.receive(&ev);
    let (_, ds) = c.tabs[0].chat.drafting_tool().expect("drafting_tool");
    project_wait_row_at(
        &c,
        &c.tabs[0],
        &mut p,
        &mut out,
        ds + DRAFTING_REVEAL_DELAY - ms(1),
    );
    assert_eq!(out.drafting_verb, None);
    project_wait_row_at(&c, &c.tabs[0], &mut p, &mut out, ds + DRAFTING_REVEAL_DELAY);
    assert!(out.drafting_verb.as_deref().is_some_and(|v| !v.is_empty()));

    // Compaction and provider_wait (gated on online).
    let cmp = json!({"type": "status.update", "payload": {"kind": "compacting"}});
    c.tabs[0].chat.receive(&cmp);
    c.tabs[0].chat.provider_wait = "Rate limit backoff".into();
    project_wait_row_at(&c, &c.tabs[0], &mut p, &mut out, ds);
    assert!(out.compacting && out.provider_wait.as_deref() == Some("Rate limit backoff"));
    c.phase = Phase::Lost;
    project_wait_row_at(&c, &c.tabs[0], &mut p, &mut out, ds);
    assert_eq!(out.provider_wait, None);
    c.phase = Phase::Online;

    // Thought -> AfterTool -> Gap + blank model fallback.
    let rsn = json!({"type": "reasoning.delta", "payload": {"text": "hmm"}});
    c.tabs[0].chat.receive(&rsn);
    let tt = ds + s(5);
    project_wait_row_at(&c, &c.tabs[0], &mut p, &mut out, tt);
    assert_eq!(out.kind, WaitPhaseKind::Gap); // the thought itself is on screen
    assert_eq!(out.thinking_elapsed_s, 0);
    project_wait_row_at(&c, &c.tabs[0], &mut p, &mut out, tt + s(26));
    assert_eq!(out.thinking_elapsed_s, 26);

    let call = json!({"name": "read_file", "call_id": "c1"});
    c.tabs[0]
        .chat
        .receive(&json!({"type": "tool.start", "payload": call}));
    c.tabs[0]
        .chat
        .receive(&json!({"type": "tool.complete", "payload": call}));
    project_wait_row_at(&c, &c.tabs[0], &mut p, &mut out, tt + s(27));
    assert_eq!(out.kind, WaitPhaseKind::AfterTool);

    let msg = json!({"type": "message.delta", "payload": {"text": "Answer"}});
    c.tabs[0].chat.receive(&msg);
    project_wait_row_at(&c, &c.tabs[0], &mut p, &mut out, tt + s(28));
    assert_eq!(out.kind, WaitPhaseKind::Gap);

    (c.default_model, c.tabs[0].chat.model) = (Model::default(), Model::default());
    project_wait_row_at(&c, &c.tabs[0], &mut p, &mut out, tt + s(29));
    assert_eq!(out.model_display, None);

    // Tick cadence predicate.
    let (sh, mut ws) = (ShellState::default(), LoadedWorkspace::empty(None));
    assert_eq!(status_tick_interval_for(&sh, &ws), s(5));
    ws.transcript.busy = true;
    assert_eq!(status_tick_interval_for(&sh, &ws), s(1));
    ws.transcript.busy = false;
    ws.transcript.wait.compacting = true;
    assert_eq!(status_tick_interval_for(&sh, &ws), s(1));
    ws.transcript.wait = WaitRowModel::default();
    ws.composer.subagents.seed_count = 2;
    assert_eq!(status_tick_interval_for(&sh, &ws), s(5));
    ws.composer.subagents.expanded = true;
    assert_eq!(status_tick_interval_for(&sh, &ws), s(1));
    ws.composer.subagents.seed_count = 0;
    assert_eq!(status_tick_interval_for(&sh, &ws), s(5));
}

#[gpui::test]
fn actions_route_only_to_owned_online_tab_and_clear_draft_on_queued(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let (mut c, mut rx) = online_client("default");
    (c.tabs[0].chat.id, c.tabs[0].chat.stored) = ("sess-1".into(), "sess-1".into());
    c.tabs[0].chat.subagents = vec![
        sub("sa-1", SubagentStatus::Running, "Own task"),
        sub("sa-done", SubagentStatus::Completed, "Finished"),
    ];
    let mut other = Tab::new(2);
    other.chat.id = "sess-2".into();
    other.chat.subagents = vec![sub("sa-foreign", SubagentStatus::Running, "Other")];
    c.tabs.push(other);
    cx.update(|cx| cx.set_global(ProtocolClientGlobal(c)));

    let win = cx.add_window(|w, cx| {
        let mut ws = WingsWorkspace::new_for_options(RuntimeOptions::default(), w, cx);
        ws.connection_mode = ConnectionMode::Connected;
        ws.live.last_phase = Some(Phase::Online);
        ws
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    let t0 = Instant::now();
    let act = |ws: &mut WingsWorkspace, a, cx: &mut gpui::Context<WingsWorkspace>| {
        handle_at(ws, a, t0, 10_000, cx);
    };
    type Pcg = ProtocolClientGlobal;
    use SubagentAction as Sa;

    let seed_tab0 = |c: &mut Client| {
        c.tabs[0].chat.subagents = vec![
            sub("sa-1", SubagentStatus::Running, "Own task"),
            sub("sa-done", SubagentStatus::Completed, "Finished"),
        ];
    };
    let reply_keep = |c: &mut Client, rpcs: &[Rpc]| {
        reply_all(c, rpcs);
        seed_tab0(c);
    };

    win.update(&mut vcx, |ws, _w, cx| {
        ws.handle_composer_action(ComposerAction::Subagent(Sa::ToggleSection), cx);
        assert!(ws.workspace.composer.subagents.expanded);
        let exp = drain(&mut rx);
        assert_eq!(names(&exp), vec!["subagent.list"]);
        cx.update_global::<Pcg, _>(|g, _| reply_keep(&mut g.0, &exp));

        act(ws, Sa::Select(Some("sa-1".into())), cx);
        let sel = drain(&mut rx);
        assert_eq!(names(&sel), vec!["subagent.tail"]);
        cx.update_global::<Pcg, _>(|g, _| reply_keep(&mut g.0, &sel));

        // Non-native nav hides pane and suppresses 2 s tail poll.
        ws.shell.active_nav = NavDestination::Settings;
        assert!(!tick_polls_at(
            ws,
            true,
            t0 + SUBAGENT_TAIL_POLL,
            12_000,
            cx
        ));
        let nav_rpcs = drain(&mut rx);
        assert!(!names(&nav_rpcs).contains(&"subagent.tail"));
        cx.update_global::<Pcg, _>(|g, _| reply_keep(&mut g.0, &nav_rpcs));
        ws.shell.active_nav = NavDestination::Chats;

        // Visible tick advances subagents.now_ms and returns true for redraw.
        assert!(tick_polls_at(ws, true, t0 + s(3), 13_000, cx));
        assert_eq!(ws.workspace.composer.subagents.now_ms, 13_000);
        let vis_rpcs = drain(&mut rx);
        cx.update_global::<Pcg, _>(|g, _| reply_keep(&mut g.0, &vis_rpcs));

        // Focus is not a reason to download again (RELOAD-RULES.md Rule 5).
        on_window_focus_at(ws, t0 + s(4), cx);
        assert!(drain(&mut rx).is_empty());

        // SetDraft + Steer routes to owned online tab; queued reply clears draft.
        act(
            ws,
            Sa::SetDraft("sa-1".into(), "  narrow scope  ".into()),
            cx,
        );
        act(ws, Sa::Steer("sa-1".into()), cx);
        let st = drain(&mut rx);
        assert_eq!(names(&st), vec!["subagent.steer"]);
        assert_eq!(st[0].2["session_id"], "sess-1");
        assert_eq!(st[0].2["text"], "narrow scope");
        cx.update_global::<Pcg, _>(|g, _| {
            reply_ok(&mut g.0, None, st[0].0, json!({"status": "queued"}))
        });
        ws.project_client_now(cx);
        assert!(!ws.workspace.composer.subagents.drafts.contains_key("sa-1"));

        // Rejected steer keeps draft.
        act(ws, Sa::SetDraft("sa-1".into(), "keep me".into()), cx);
        act(ws, Sa::Steer("sa-1".into()), cx);
        let rej = drain(&mut rx);
        assert_eq!(names(&rej), vec!["subagent.steer"]);
        cx.update_global::<Pcg, _>(|g, _| {
            reply_ok(&mut g.0, None, rej[0].0, json!({"status": "rejected"}))
        });
        ws.project_client_now(cx);
        assert_eq!(ws.workspace.composer.subagents.drafts["sa-1"], "keep me");

        // Interrupt routes to owned live subagent.
        act(ws, Sa::Interrupt("sa-1".into()), cx);
        let ir = drain(&mut rx);
        assert_eq!(names(&ir), vec!["subagent.interrupt"]);
        cx.update_global::<Pcg, _>(|g, _| {
            reply_ok(&mut g.0, None, ir[0].0, json!({"found": true}))
        });

        // Foreign, completed, and blank draft fail closed.
        for a in [
            Sa::SetDraft("sa-foreign".into(), "hijack".into()),
            Sa::Steer("sa-foreign".into()),
            Sa::Interrupt("sa-foreign".into()),
            Sa::Interrupt("sa-done".into()),
            Sa::SetDraft("sa-1".into(), "   ".into()),
            Sa::Steer("sa-1".into()),
        ] {
            act(ws, a, cx);
        }
        assert!(drain(&mut rx).is_empty());

        // Offline, fixture, Phase::Lost, empty chat.id, and no active tab fail closed.
        act(ws, Sa::SetDraft("sa-1".into(), "retry".into()), cx);
        let deny = |ws: &mut WingsWorkspace, cx: &mut gpui::Context<WingsWorkspace>| {
            act(ws, Sa::Steer("sa-1".into()), cx);
            act(ws, Sa::Interrupt("sa-1".into()), cx);
        };
        for mode in [
            ConnectionMode::Disconnected,
            ConnectionMode::Connecting,
            ConnectionMode::Fixture,
        ] {
            ws.connection_mode = mode;
            deny(ws, cx);
        }
        ws.connection_mode = ConnectionMode::Connected;
        cx.update_global::<Pcg, _>(|g, _| g.0.phase = Phase::Lost);
        deny(ws, cx);
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.phase = Phase::Online;
            g.0.tabs[0].chat.id.clear();
        });
        deny(ws, cx);
        cx.update_global::<Pcg, _>(|g, _| g.0.tabs.clear());
        deny(ws, cx);
        assert!(drain(&mut rx).is_empty());

        ws.live.reset_for_offline();
        assert!(!tick_polls_at(ws, true, t0, 12_000, cx));
    })
    .expect("workspace actions");
}

#[gpui::test]
fn subagent_ui_state_clears_across_disconnect_setup_and_collapsed_reconnect(
    cx: &mut gpui::TestAppContext,
) {
    install_test_guards();
    let (mut c, mut rx) = online_client("default");
    let seed = |c: &mut Client| {
        c.phase = Phase::Online;
        (c.tabs[0].chat.id, c.tabs[0].chat.stored) = ("sess-1".into(), "sess-1".into());
        c.tabs[0].chat.subagents = vec![sub("sa-1", SubagentStatus::Running, "Work")];
    };
    seed(&mut c);
    cx.update(|cx| cx.set_global(ProtocolClientGlobal(c)));
    let win = cx.add_window(|w, cx| {
        let mut ws = WingsWorkspace::new_for_options(RuntimeOptions::default(), w, cx);
        ws.connection_mode = ConnectionMode::Connected;
        ws.live.last_phase = Some(Phase::Online);
        ws
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    type Pcg = ProtocolClientGlobal;
    let populate = |ws: &mut WingsWorkspace| {
        let sa = &mut ws.workspace.composer.subagents;
        (sa.expanded, sa.selected_id) = (true, Some("sa-1".into()));
        sa.drafts.insert("sa-1".into(), "keep working".into());
    };
    let check = |ws: &WingsWorkspace, kept: bool| {
        let sa = &ws.workspace.composer.subagents;
        assert_eq!(sa.expanded, kept);
        assert_eq!(sa.selected_id.as_deref(), kept.then_some("sa-1"));
        assert_eq!(sa.drafts.is_empty(), !kept);
    };
    win.update(&mut vcx, |ws, w, cx| {
        ws.sync_from_client(w, cx);
        populate(ws);
        ws.sync_from_client(w, cx);
        check(ws, true);

        // disconnect() -> Phase::Setup with fresh Tab::new(0) clears via reset_pending.
        ws.disconnect(cx);
        check(ws, false);
        cx.update_global::<Pcg, _>(|g, _| {
            assert_eq!((g.0.phase, g.0.tabs.len()), (Phase::Setup, 1));
            seed(&mut g.0);
        });
        ws.sync_from_client(w, cx);
        check(ws, false);

        // Direct Online -> Setup clears and stays cleared after projection.
        populate(ws);
        cx.update_global::<Pcg, _>(|g, _| g.0.phase = Phase::Setup);
        ws.sync_from_client(w, cx);
        check(ws, false);
        cx.update_global::<Pcg, _>(|g, _| seed(&mut g.0));
        ws.sync_from_client(w, cx);

        // Collapsed drops clear immediately and stay cleared across same-tab reconnect.
        for left in [Phase::Lost, Phase::Setup, Phase::Connecting] {
            populate(ws);
            ws.record_collapsed_drop(left, true);
            check(ws, false);
            populate(ws);
            ws.sync_from_client(w, cx);
            check(ws, false);
            assert_eq!(ws.workspace.composer.subagents.live.len(), 1);
        }

        // reset_for_offline() clears via reset_pending with active_tab == None; steady-state keeps.
        populate(ws);
        ws.live.reset_for_offline();
        ws.project_client_now(cx);
        check(ws, false);
        populate(ws);
        ws.sync_from_client(w, cx);
        check(ws, true);
        let _ = drain(&mut rx);
    })
    .expect("disconnect and reconnect reset");
}
