use std::rc::Rc;

use wings_protocol::core::status_stack::{GOAL_STALE_AFTER_SECS, SessionControlSnapshot, Stamp};

use super::*;
use crate::model::{StatusUi, record_click_actions};

fn goal(status: &str) -> SessionControlGoal {
    SessionControlGoal {
        title: "Ship the release".into(),
        status: status.into(),
        turns_used: 1,
        max_turns: 4,
        created_at: Stamp::new(1_000.0),
        ..Default::default()
    }
}

fn state(goal: SessionControlGoal, loop_status: &str, beat_status: &str) -> ComposerState {
    let mut state = ComposerState {
        status_ui: StatusUi {
            fixed_now: Stamp::new(1_060.0),
            ..Default::default()
        },
        ..Default::default()
    };
    state.subagents.has_runtime = true;
    state.status_stack.control.snapshot = Some(SessionControlSnapshot {
        goal: Some(goal),
        loop_ctl: Some(SessionControlLoop {
            prompt: "Poll".into(),
            status: loop_status.into(),
            mode: "interval".into(),
            interval_seconds: 300,
            ticks_fired: 2,
            times: 5,
            next_due_at: Stamp::new(1_312.0),
            ..Default::default()
        }),
        heartbeat: Some(SessionControlHeartbeat {
            prompt: "Ping".into(),
            status: beat_status.into(),
            interval_seconds: 3_600,
            fire_count: 1,
            created_at: Stamp::new(1_000.0),
            ..Default::default()
        }),
    });
    state
}

/// Every action a click could run on the closed sections.
fn clicks(state: &ComposerState) -> Vec<ComposerAction> {
    let handler: ActionHandler = Rc::new(|_, _, _| {});
    let (_, actions) = record_click_actions(|| render(state, &Theme::dark(), &handler));
    actions
}

fn ask(confirm: ControlConfirm) -> ComposerAction {
    status(StatusAction::Confirm(confirm))
}

#[test]
fn goal_buttons_follow_its_state() {
    let toggles = [ControlKind::Goal, ControlKind::Loop, ControlKind::Heartbeat]
        .map(|kind| status(StatusAction::Toggle(kind)));
    let edit = status(StatusAction::EditGoal);
    let stop = ask(ControlConfirm::ClearGoal);
    let cases = [
        (
            "active",
            vec![edit.clone(), run("goal.pause"), stop.clone()],
        ),
        (
            "paused",
            vec![edit.clone(), run("goal.resume"), stop.clone()],
        ),
        (
            "waiting",
            vec![edit.clone(), run("goal.unwait"), run("goal.pause"), stop],
        ),
        // Nothing is lost by removing a finished goal, so it does not ask.
        ("done", vec![run("goal.clear")]),
    ];
    for (state_name, want) in cases {
        let state = state(goal(state_name), "active", "active");
        let got: Vec<_> = clicks(&state)
            .into_iter()
            .filter(|a| {
                !toggles.contains(a)
                    && !matches!(a, ComposerAction::Status(StatusAction::OpenMenu(_)))
            })
            .collect();
        assert_eq!(got, want, "{state_name}");
    }
}

#[test]
fn a_stale_goal_is_dismissed_without_asking_but_only_on_live_data() {
    let mut state = state(goal("active"), "done", "paused");
    let now = 1_000.0 + GOAL_STALE_AFTER_SECS + 1.0;
    state.status_ui.fixed_now = Stamp::new(now);
    assert!(clicks(&state).contains(&run("goal.clear")));
    state.busy = true;
    assert!(!clicks(&state).contains(&run("goal.clear")));
    assert!(clicks(&state).contains(&ask(ControlConfirm::ClearGoal)));
    state.busy = false;
    state.status_stack.control.error = Some("offline".into());
    assert!(!clicks(&state).contains(&run("goal.clear")));
}

#[test]
fn nothing_can_be_pressed_twice_or_without_a_live_chat() {
    let mut state = state(goal("active"), "active", "active");
    state.status_ui.goal_open = true;
    let only_reads = |state: &ComposerState| {
        clicks(state).iter().all(|a| {
            matches!(
                a,
                ComposerAction::Status(StatusAction::Toggle(_) | StatusAction::Copy(_))
            )
        })
    };
    assert!(!only_reads(&state));
    state.status_stack.control.pending_action = Some("goal.pause".into());
    assert!(only_reads(&state));
    state.status_stack.control.pending_action = None;
    state.subagents.has_runtime = false;
    assert!(only_reads(&state));
}

#[test]
fn an_open_goal_offers_copy_criteria_and_details() {
    let mut goal = goal("active");
    goal.subgoals = vec!["Tests pass".into(), "Docs updated".into()];
    goal.contract.outcome = "Released".into();
    let mut state = state(goal, "active", "active");
    state.status_ui.goal_open = true;
    let got = clicks(&state);
    let copy = |text: &str| status(StatusAction::Copy(text.into()));
    for want in [
        copy("Ship the release"),
        copy("Tests pass"),
        ask(ControlConfirm::RemoveCriterion(1)),
        ask(ControlConfirm::RemoveCriterion(2)),
        ask(ControlConfirm::ClearCriteria),
        status(StatusAction::AddCriterion),
        status(StatusAction::ShowGoalDetails),
    ] {
        assert!(got.contains(&want), "{want:?}");
    }
}

#[test]
fn headers_read_like_desktop() {
    let state = state(goal("active"), "active", "active");
    let snapshot = state.status_stack.control.snapshot.unwrap();
    assert_eq!(
        loop_header(&snapshot.loop_ctl.unwrap(), 1_060.0),
        "Loop active · Run 2/5 · next 00:04:12"
    );
    let beat = snapshot.heartbeat.unwrap();
    assert_eq!(
        heartbeat_header(&beat, 1_060.0),
        "Heartbeat active · every 1h · next 00:59:00"
    );
    assert!(
        heartbeat_header(&beat, 9_000.0).ends_with(s::STATUS_STACK_CONTROL_DUE_WAITING_FOR_IDLE)
    );
    assert_eq!(countdown(100_000.0, 0.0), "1d 03:46:40");
    assert_eq!(countdown(1.2, 0.0), "00:00:02");
    assert_eq!(countdown(0.0, 5.0), "00:00:00");
}

#[test]
fn a_closed_error_stays_closed_until_another_one_comes() {
    let mut state = state(goal("active"), "active", "active");
    state.status_stack.control.error = Some("no route".into());
    let read = visible_error(&state).unwrap();
    state.status_stack.control.error_from_action = true;
    assert_ne!(visible_error(&state).unwrap(), read);
    assert!(state.apply_action(status(StatusAction::DismissControlError)));
    assert_eq!(visible_error(&state), None);
    state.status_stack.control.error = Some("denied".into());
    assert!(visible_error(&state).is_some());
}

#[test]
fn late_read_error_is_hidden_while_busy_and_shown_when_idle() {
    let mut state = state(goal("active"), "active", "active");
    let late = "request timed out after 30s: session.control.read";
    state.status_stack.control.error = Some(late.into());
    state.busy = true;
    assert_eq!(visible_error(&state), None);
    state.busy = false;
    assert!(visible_error(&state).is_some_and(|e| e.contains(late)));
    // An action timeout still alerts while busy.
    state.busy = true;
    state.status_stack.control.error_from_action = true;
    assert!(visible_error(&state).is_some());
}

#[test]
fn finished_goal_row_stays_rendered_before_runtime_rebinds() {
    let noop: ActionHandler = std::rc::Rc::new(|_, _, _| {});
    let mut state = state(goal("done"), "done", "active");
    state.subagents.has_runtime = false;
    assert_eq!(render(&state, &Theme::dark(), &noop).len(), 3);
    // Keep only the finished goal to confirm it is not dropped when unbound.
    if let Some(snap) = state.status_stack.control.snapshot.as_mut() {
        snap.loop_ctl = None;
        snap.heartbeat = None;
    }
    assert_eq!(render(&state, &Theme::dark(), &noop).len(), 1);
}
