//! How tall the painted subagent rows are, whatever the task text holds.

use std::collections::HashMap;
use std::rc::Rc;

use gpui::{
    Context, IntoElement, ParentElement, Render, Styled, TestAppContext, VisualTestContext, Window,
    div,
};
use wings_protocol::core::subagents::{RosterTask, SubagentProgress, SubagentStatus};
use wings_ui::Theme;
use wings_ui::scale::px;

use super::*;
use crate::model::ComposerState;
use crate::status_stack::layout::render_dock_tray;

const WORKER_TASK: &str = "You are a read-only security worker in an existing scan.\nscanId: scan_00000000000000000000000000000001\nattemptId: att_00000000000000000000000000000001";

struct Tray {
    state: ComposerState,
    width: f32,
}

impl Render for Tray {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::dark();
        let handler: ActionHandler = Rc::new(|_, _, _| {});
        div().w(px(self.width)).child(render_dock_tray(
            &self.state,
            theme.border_field(),
            &theme,
            &handler,
        ))
    }
}

fn live(id: usize, goal: &str, line: &str, status: SubagentStatus) -> SubagentProgress {
    SubagentProgress {
        id: format!("sub-{id}"),
        parent_id: None,
        goal: goal.to_owned(),
        session_id: None,
        delegation_id: None,
        model: None,
        status,
        task_count: 1,
        task_index: 0,
        started_at_ms: 1_000,
        updated_at_ms: 1_000,
        duration_ms: None,
        summary: None,
        current_tool: None,
        stream: vec![line.to_owned()],
    }
}

fn seed(goal: &str, status: SubagentStatus) -> RosterTask {
    RosterTask {
        id: "sub-seed".into(),
        goal: goal.to_owned(),
        status,
        started_at_ms: 1_000,
    }
}

fn stack(live: Vec<SubagentProgress>, seeds: Vec<RosterTask>) -> ComposerState {
    let subagents = SubagentStackState {
        live,
        seed_count: seeds.len(),
        seed_tasks: seeds,
        expanded: true,
        now_ms: 61_000,
        has_runtime: true,
        ..SubagentStackState::default()
    };
    ComposerState {
        subagents,
        ..ComposerState::default()
    }
}

fn paint(cx: &mut TestAppContext, state: ComposerState, width: f32) -> VisualTestContext {
    let window = cx.add_window(|_, _| Tray { state, width });
    let vcx = VisualTestContext::from_window(window.into(), cx);
    vcx.run_until_parked();
    vcx
}

fn row_height(cx: &mut TestAppContext, state: ComposerState, width: f32) -> f32 {
    let mut vcx = paint(cx, state, width);
    let row = vcx.debug_bounds("status-row").expect("a painted row");
    wings_ui::scale::design(row.size.height)
}

#[gpui::test]
fn a_row_is_two_lines_whatever_its_task_holds(cx: &mut TestAppContext) {
    use SubagentStatus::{Queued, Running};
    let long_word = "x".repeat(6_000);
    let texts = [
        WORKER_TASK,
        "Read\tthe\tnotes",
        "Read the notes\r\nWrite the answer\r\n",
        "\n\n  \n\tRead the notes",
        "Read\u{2028}the\u{2029}notes\u{b}and\u{c}answer\u{85}now",
        long_word.as_str(),
    ];
    let plain = "Read the notes";
    // A first line that fits shows the breaks after it; a cut one hides them.
    for (status, width) in [(Running, 1_600.0), (Queued, 1_600.0), (Running, 420.0)] {
        let one = row_height(
            cx,
            stack(vec![live(0, plain, plain, status)], vec![]),
            width,
        );
        assert_eq!(one, SUBAGENT_ROW_HEIGHT_PX);
        let one_seed = row_height(cx, stack(vec![], vec![seed(plain, status)]), width);
        assert_eq!(one_seed, one);
        for text in texts {
            let label = text.chars().take(24).collect::<String>();
            let task = row_height(cx, stack(vec![live(0, text, plain, status)], vec![]), width);
            assert_eq!(task, one, "live task {label:?}");
            let line = row_height(cx, stack(vec![live(0, plain, text, status)], vec![]), width);
            assert_eq!(line, one, "activity {label:?}");
            let seeded = row_height(cx, stack(vec![], vec![seed(text, status)]), width);
            assert_eq!(seeded, one, "seed task {label:?}");
        }
    }
}

fn eight() -> ComposerState {
    let rows = (0..8).map(|i| live(i, WORKER_TASK, "Reading\nfiles", SubagentStatus::Running));
    let mut state = stack(rows.collect(), vec![]);
    let branch = |name: &str| SharedString::from(name.to_owned());
    state.subagents.branches = HashMap::from([
        ("sub-1".to_owned(), branch("main")),
        ("sub-2".to_owned(), branch(&"feature/".repeat(40))),
    ]);
    state.subagents.fold_rows();
    state
}

/// Desktop gives the list a quarter of the window (`max-h-[25vh]`) and scrolls the rest.
#[gpui::test]
fn eight_subagents_get_a_quarter_of_the_window_at_every_scale(cx: &mut TestAppContext) {
    let all = 8.0 * SUBAGENT_ROW_HEIGHT_PX;
    for scale in [1.0, 1.25, 1.5] {
        wings_ui::scale::set_interface_scale(scale);
        for (view_h, width) in [
            (1_400.0, 720.0),
            (1_400.0, 260.0),
            (1_000.0, 720.0),
            (640.0, 260.0),
        ] {
            let mut vcx = paint(cx, eight(), width);
            vcx.simulate_resize(gpui::size(px(1_000.0), px(view_h)));
            vcx.run_until_parked();
            let list = vcx.debug_bounds("composer-subagents-list").expect("list");
            let list = wings_ui::scale::design(list.size.height);
            let want = all.min(view_h * 0.25);
            assert!(
                (list - want).abs() < 1.0,
                "{scale} {view_h}: {list} for {want}"
            );
        }
    }
    wings_ui::scale::set_interface_scale(1.0);
}

#[gpui::test]
fn the_branch_stands_before_the_time_and_leaves_room_for_the_task(cx: &mut TestAppContext) {
    for (id, width) in [(1, 420.0), (2, 420.0), (2, 260.0)] {
        let mut state = eight();
        state.subagents.live = vec![state.subagents.live.swap_remove(id)];
        state.subagents.fold_rows();
        let mut vcx = paint(cx, state, width);
        let mut at = |name| vcx.debug_bounds(name).expect(name);
        let (task, branch) = (at("composer-subagent-task"), at("composer-subagent-branch"));
        let (time, row) = (at("composer-subagent-elapsed"), at("status-row"));
        assert!(task.right() <= branch.left() && branch.right() <= time.left());
        assert!(time.right() <= row.right());
        assert!(branch.size.width <= px(SUBAGENT_BRANCH_MAX_W_PX));
        assert!(task.size.width > px(20.0), "{:?}", task.size.width);
        assert_eq!(row.size.height, px(SUBAGENT_ROW_HEIGHT_PX));
    }
}

#[test]
fn rows_fold_once_and_the_detail_keeps_the_text() {
    let state = eight();
    let sub = &state.subagents;
    assert_eq!(sub.lines.len(), 8);
    assert!(!sub.lines[0].task.contains('\n') && sub.lines[0].task.contains("scan. scanId:"));
    assert_eq!(sub.lines[0].activity, "Reading files");
    assert_eq!(sub.live[0].goal, WORKER_TASK);
}

#[test]
fn the_clock_moves_when_a_shown_second_does() {
    let mut state = stack(vec![live(0, "a", "", SubagentStatus::Running)], vec![]);
    let sub = &mut state.subagents;
    assert_eq!((sub.now_ms, sub.live[0].started_at_ms), (61_000, 1_000));
    assert!(!sub.clock_moves(61_999) && sub.clock_moves(62_000));
    sub.selected_id = Some("sub-0".into());
    assert!(sub.clock_moves(61_001), "an open detail shows ages");
    sub.selected_id = None;
    sub.live[0].status = SubagentStatus::Queued;
    assert!(!sub.clock_moves(90_000), "a waiting row shows no time");
}
