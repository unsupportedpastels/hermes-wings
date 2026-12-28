use super::git::{active_branch_label, active_workspace_label, identity};
use super::*;
use crate::model::{ActionHandler, COMPOSER_SCROLLED_UP_OPACITY, ComposerState};
use crate::view::{COMPOSER_MIN_HEIGHT_PX, build_composer_surface_inner, render_composer};
use gpui::{Display, IntoElement, Overflow, Styled, div, px};
use std::rc::Rc;
use wings_i18n::generated::strings;
use wings_ui::Theme;

#[test]
fn context_header_omits_git_branch_indicator_outside_real_git_branch() {
    let handler: ActionHandler = Rc::new(|_, _, _| {});
    let bad = [
        None,
        Some(""),
        Some(" \t "),
        Some(strings::STATUS_STACK_CODING_NO_BRANCH),
        Some(" No branch "),
        Some("no branch"),
    ];
    for theme in [Theme::dark(), Theme::light()] {
        let empty = ComposerState::default();
        assert!(!has_context_header(&empty) && identity(&empty, &theme, &handler).is_none());
        let mut card = render_composer(&empty, &theme, |_, _, _| {});
        assert_eq!(
            card.style().min_size.height,
            Some(px(COMPOSER_MIN_HEIGHT_PX).into())
        );
        let _ = card.into_any_element();
        for branch in bad {
            let s = ComposerState {
                workspace_label: Some("home".into()),
                branch_label: branch.map(str::to_owned),
                ..ComposerState::default()
            };
            assert!(!has_context_header(&s) && identity(&s, &theme, &handler).is_none());
            let _ =
                build_composer_surface_inner(&s, div(), true, &theme, &handler).into_any_element();
        }
        for (ws, raw, e_ws, e_br) in [
            (Some("wings"), "main", Some("wings"), "main"),
            (Some("  wings  "), "  feat/w28  ", Some("wings"), "feat/w28"),
            (
                Some("wings"),
                strings::STATUS_STACK_CODING_DETACHED,
                Some("wings"),
                "detached",
            ),
            (None, "main", None, "main"),
        ] {
            let s = ComposerState {
                workspace_label: ws.map(str::to_owned),
                branch_label: Some(raw.into()),
                ..ComposerState::default()
            };
            assert_eq!(
                (active_workspace_label(&s), active_branch_label(&s)),
                (e_ws, Some(e_br))
            );
            assert!(has_context_header(&s));
            let Some((mut l, mut i)) = identity(&s, &theme, &handler) else {
                panic!("expected header");
            };
            assert_eq!(
                l.style().size.width,
                Some(px(CODING_ROW_ICON_SLOT_PX).into())
            );
            assert_eq!(
                i.style().gap.width,
                Some(px(CODING_ROW_IDENTITY_GAP_PX).into())
            );
            let mut h = render_context_header(&s, &theme, &handler);
            assert_eq!(
                h.style().min_size.height,
                Some(px(CODING_ROW_MIN_HEIGHT_PX).into())
            );
            assert_eq!(h.style().gap.width, Some(px(CODING_ROW_GAP_PX).into()));
            let _ = (
                l.into_any_element(),
                i.into_any_element(),
                h.into_any_element(),
            );
        }
    }
}

#[test]
fn scrolled_up_dims_only_fade_and_tray_content_when_unfocused() {
    let handler: ActionHandler = Rc::new(|_, _, _| {});
    for theme in [Theme::dark(), Theme::light()] {
        for (scrolled_up, focused, want_dim) in [
            (false, false, false),
            (false, true, false),
            (true, true, false),
            (true, false, true),
        ] {
            let s = ComposerState {
                scrolled_up,
                focused,
                background_task_count: 1,
                show_status_grip: true,
                branch_label: Some("main".into()),
                ..ComposerState::default()
            };
            let want = want_dim.then_some(COMPOSER_SCROLLED_UP_OPACITY);
            assert_eq!(apply_scrolled_up_fade(div(), &s).style().opacity, want);
            assert_eq!(
                render_status_tray_content(&s, &theme, &handler)
                    .style()
                    .opacity,
                want
            );
            assert_eq!(
                render_status_tray(&s, theme.border_hairline(), &theme, &handler)
                    .style()
                    .opacity,
                None
            );
        }
    }
}

#[test]
fn expanded_tray_uses_bounded_block_scroll_and_closed_drawer_hides_tray() {
    let handler: ActionHandler = Rc::new(|_, _, _| {});
    let theme = Theme::dark();
    let mut s = ComposerState {
        background_task_count: 1,
        show_status_grip: true,
        branch_label: Some("main".into()),
        status_stack_expanded: true,
        ..ComposerState::default()
    };
    let mut tray = render_status_tray(&s, theme.border_field(), &theme, &handler);
    assert_eq!(tray.style().size.height, None);
    assert_eq!(
        tray.style().min_size.height,
        Some(px(STATUS_TRAY_HEIGHT_PX).into())
    );
    assert_eq!(
        tray.style().max_size.height,
        Some(px(STATUS_TRAY_MAX_HEIGHT_PX).into())
    );
    let mut scroll = render_status_tray_scroll(&s, &theme, &handler);
    assert_eq!(scroll.style().display, Some(Display::Flex));
    assert_eq!(scroll.style().overflow.y, Some(Overflow::Hidden));
    let mut inner = render_status_tray_content(&s, &theme, &handler);
    assert_eq!(inner.style().display, Some(Display::Flex));
    assert_eq!(inner.style().overflow.y, Some(Overflow::Hidden));
    let mut flat_body = render_section_body("test-flat-body", 120.0, true, vec![]);
    assert_ne!(flat_body.style().display, Some(Display::Flex));
    assert_eq!(flat_body.style().overflow.y, Some(Overflow::Scroll));
    let _ = flat_body.into_any_element();
    s.status_drawer_open = false;
    assert!(!has_context_header(&s));
    let h2: ActionHandler = Rc::new(|_, _, _| {});
    let _w = wrap_composer_with_status_stack(div(), 960.0, &s, theme.border_field(), &theme, &h2);
    assert_eq!(Rc::strong_count(&h2), 2);
    assert_eq!(todos_count_label(1, 3, false), "Tasks 1/3");
    assert_eq!(todos_count_label(2, 2, true), "Previous tasks 2/2");
    assert_eq!(exit_code_label(137), "exit 137");
    assert_eq!(goal_turn_label(2, 5).as_deref(), Some("Turn 2/5"));
    assert_eq!(goal_turn_label(3, 0).as_deref(), Some("Turn 3"));
    assert_eq!(loop_run_label(1, 4).as_deref(), Some("Run 1/4"));
    let _ = (
        tray.into_any_element(),
        scroll.into_any_element(),
        inner.into_any_element(),
    );
}

#[test]
fn subagent_header_and_controls_stay_pinned_outside_scrolling_transcript() {
    use crate::model::record_click_actions;
    use crate::status_stack_subagents::{
        SUBAGENT_CONTROLS_BASE_H_PX, SUBAGENT_DETAIL_TRANSCRIPT_MIN_H_PX, SUBAGENT_FEEDBACK_H_PX,
        SUBAGENT_LIST_WITH_DETAIL_MAX_H_PX, SUBAGENT_SCROLL_MAX_H_PX, build_subagent_detail,
        build_subagent_list, build_subagent_transcript_scroll, subagent_body_layout,
        subagent_controls_height,
    };
    use crate::status_stack_subagents_model::{SubagentAction, SubagentStackState};
    use gpui::{ElementId, InteractiveElement, SharedString};
    use std::collections::HashMap;
    use wings_protocol::core::status_stack::{
        BackgroundProcess, BackgroundState, PreviewArtifact, SessionControlGoal,
        SessionControlSnapshot, SessionControlState, StatusStack, TodoItem, TodoStatus,
    };
    use wings_protocol::core::subagents::{
        SubagentControlFeedback, SubagentControlKind, SubagentControlStatus, SubagentProgress,
        SubagentStatus, SubagentTail,
    };
    use wings_tokens::generated::colors;

    let make_live = |i: usize| SubagentProgress {
        id: format!("sa-{i}"),
        parent_id: None,
        goal: format!("Worker task {i}"),
        session_id: Some(format!("sess-{i}")),
        delegation_id: None,
        model: None,
        status: SubagentStatus::Running,
        task_count: 1,
        task_index: i,
        started_at_ms: 1_000,
        updated_at_ms: 2_000,
        duration_ms: None,
        summary: None,
        current_tool: None,
        stream: vec!["working".into()],
    };
    let long_transcript = (0..120)
        .map(|i| format!("transcript line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let handler: ActionHandler = Rc::new(|_, _, _| {});

    // 1. Expanded subagents (1, 2, 3, 15 rows), with/without detail, with/without feedback.
    for count in [1usize, 2, 3, 15] {
        for with_detail in [false, true] {
            for with_feedback in [false, true] {
                if !with_detail && with_feedback {
                    continue;
                }
                let live: Vec<_> = (0..count).map(make_live).collect();
                let mut drafts = HashMap::new();
                let mut tails = HashMap::new();
                let mut feedback = HashMap::new();
                drafts.insert("sa-0".into(), "focus on tests".into());
                tails.insert(
                    "sa-0".into(),
                    SubagentTail {
                        available: true,
                        text: long_transcript.clone(),
                        truncated: false,
                    },
                );
                if with_feedback {
                    feedback.insert(
                        "sa-0".into(),
                        SubagentControlFeedback {
                            kind: SubagentControlKind::Steer,
                            status: SubagentControlStatus::Queued,
                            pending: false,
                            failed: false,
                            detail: None,
                        },
                    );
                }
                let state = ComposerState {
                    scrolled_up: true,
                    focused: false,
                    subagents: SubagentStackState {
                        live,
                        expanded: true,
                        selected_id: with_detail.then(|| "sa-0".into()),
                        drafts,
                        feedback,
                        tails,
                        now_ms: 9_000,
                        has_runtime: true,
                        ..SubagentStackState::default()
                    },
                    ..ComposerState::default()
                };
                let b = tray_budgets_for_state(&state);
                assert_eq!(b.pinned_h, ROW_MIN_H);
                assert!(!b.overflows_tray);
                assert!(
                    2.0 + b.pinned_h + b.total_body_h() <= STATUS_TRAY_MAX_HEIGHT_PX,
                    "overflow for count={count} detail={with_detail} fb={with_feedback}"
                );
                let lay = subagent_body_layout(&state.subagents, b.subagents);
                assert!(
                    lay.list_max_h + lay.detail_max_h
                        <= (b.subagents - SECTION_BODY_PB_PX).max(0.0)
                );
                if with_detail {
                    let want_ctl = SUBAGENT_CONTROLS_BASE_H_PX
                        + if with_feedback {
                            SUBAGENT_FEEDBACK_H_PX
                        } else {
                            0.0
                        };
                    assert_eq!(subagent_controls_height(&state.subagents, "sa-0"), want_ctl);
                    assert!(lay.list_max_h <= SUBAGENT_LIST_WITH_DETAIL_MAX_H_PX);
                    assert!(lay.transcript_max_h >= SUBAGENT_DETAIL_TRANSCRIPT_MIN_H_PX);
                    assert!(
                        2.0 + b.pinned_h
                            + SECTION_BODY_PB_PX
                            + lay.list_max_h
                            + want_ctl
                            + lay.transcript_max_h
                            <= STATUS_TRAY_MAX_HEIGHT_PX
                    );
                } else {
                    assert!(lay.list_max_h <= SUBAGENT_SCROLL_MAX_H_PX);
                    assert_eq!(lay.detail_max_h, 0.0);
                    assert_eq!(lay.transcript_max_h, 0.0);
                }

                // Verify GPUI scroll & fade invariants across dark and light themes.
                for theme in [Theme::dark(), Theme::light()] {
                    let mut tray =
                        render_status_tray(&state, theme.border_field(), &theme, &handler);
                    assert_eq!(tray.style().size.height, None);
                    assert_eq!(
                        tray.style().max_size.height,
                        Some(px(STATUS_TRAY_MAX_HEIGHT_PX).into())
                    );
                    assert_eq!(tray.style().opacity, None);
                    let mut wrap = render_status_tray_scroll(&state, &theme, &handler);
                    assert_eq!(wrap.style().overflow.y, Some(Overflow::Hidden));
                    let mut content = render_status_tray_content(&state, &theme, &handler);
                    assert_eq!(content.style().opacity, Some(COMPOSER_SCROLLED_UP_OPACITY));
                    assert_eq!(content.style().overflow.y, Some(Overflow::Hidden));

                    let (mut list, list_acts) = record_click_actions(|| {
                        build_subagent_list(
                            &state.subagents,
                            lay.list_max_h,
                            theme.color(colors::UI_PURPLE),
                            &theme,
                            &handler,
                        )
                    });
                    assert_ne!(list.style().display, Some(Display::Flex));
                    assert_eq!(list.style().overflow.y, Some(Overflow::Scroll));
                    assert_eq!(list.style().flex_shrink, Some(0.0));
                    assert!(
                        list_acts.iter().all(|a| matches!(
                            a,
                            ComposerAction::Subagent(SubagentAction::Select(_))
                        ))
                    );

                    if with_detail {
                        let (panel_opt, panel_acts) = record_click_actions(|| {
                            build_subagent_detail(&state.subagents, &theme, &handler)
                        });
                        let mut panel = panel_opt.expect("detail panel");
                        assert_eq!(panel.style().overflow.y, Some(Overflow::Hidden));
                        assert_eq!(
                            panel_acts,
                            vec![
                                ComposerAction::Subagent(SubagentAction::Steer("sa-0".into())),
                                ComposerAction::Subagent(SubagentAction::Interrupt("sa-0".into())),
                            ]
                        );
                        let (mut vp, vp_acts) = record_click_actions(|| {
                            build_subagent_transcript_scroll(
                                &state.subagents.live[0],
                                &state.subagents,
                                lay.transcript_max_h,
                                &theme,
                            )
                        });
                        assert_eq!(
                            vp.interactivity().element_id,
                            Some(ElementId::Name(SharedString::new_static(
                                "composer-subagent-detail"
                            )))
                        );
                        assert_ne!(vp.style().display, Some(Display::Flex));
                        assert_eq!(vp.style().overflow.y, Some(Overflow::Scroll));
                        assert!(
                            vp_acts.is_empty(),
                            "controls/header must not live inside transcript scroll"
                        );
                        let _ = (panel.into_any_element(), vp.into_any_element());
                    }
                    let _ = (
                        tray.into_any_element(),
                        wrap.into_any_element(),
                        content.into_any_element(),
                        list.into_any_element(),
                    );
                }
            }
        }
    }

    // 2. Non-subagent & crowded multi-section trays stay bounded with pinned headers.
    let theme = Theme::dark();
    let collapsed_todo = ComposerState {
        todos_expanded: false,
        status_stack: StatusStack {
            todos: vec![TodoItem {
                id: "t1".into(),
                content: "Single".into(),
                parent: None,
                status: TodoStatus::Pending,
            }],
            ..StatusStack::default()
        },
        ..ComposerState::default()
    };
    let mut single_tray =
        render_status_tray(&collapsed_todo, theme.border_field(), &theme, &handler);
    assert_eq!(
        single_tray.style().size.height,
        Some(px(STATUS_TRAY_HEIGHT_PX).into())
    );
    let _ = single_tray.into_any_element();

    let crowded = ComposerState {
        todos_expanded: true,
        status_stack_expanded: true,
        status_stack: StatusStack {
            todos: (0..20)
                .map(|i| TodoItem {
                    id: format!("t-{i}"),
                    content: format!("Task {i}"),
                    parent: None,
                    status: TodoStatus::Pending,
                })
                .collect(),
            background: (0..12)
                .map(|i| BackgroundProcess {
                    id: format!("b-{i}"),
                    title: format!("Job {i}"),
                    state: BackgroundState::Running,
                    exit_code: None,
                    output: None,
                })
                .collect(),
            control: SessionControlState::showing(Some(SessionControlSnapshot {
                goal: Some(SessionControlGoal {
                    title: "Ship".into(),
                    status: "active".into(),
                    turns_used: 1,
                    max_turns: 3,
                    ..SessionControlGoal::default()
                }),
                loop_ctl: None,
                heartbeat: None,
            })),
            previews: (0..8)
                .map(|i| PreviewArtifact {
                    id: format!("p-{i}"),
                    label: format!("File {i}"),
                    target: format!("out-{i}.html"),
                    cwd: ".".into(),
                })
                .collect(),
            ..StatusStack::default()
        },
        subagents: SubagentStackState {
            live: (0..5).map(make_live).collect(),
            expanded: true,
            selected_id: Some("sa-0".into()),
            has_runtime: true,
            ..SubagentStackState::default()
        },
        ..ComposerState::default()
    };
    let cb = tray_budgets_for_state(&crowded);
    assert!(cb.overflows_tray);
    assert!(cb.todos > 0.0 && cb.subagents > 0.0 && cb.background > 0.0 && cb.previews > 0.0);
    let clay = subagent_body_layout(&crowded.subagents, cb.subagents);
    assert!(clay.list_max_h + clay.detail_max_h <= (cb.subagents - SECTION_BODY_PB_PX).max(0.0));
    let _ = render_status_tray(&crowded, theme.border_field(), &theme, &handler).into_any_element();

    let mut sub_body =
        render_section_body("composer-status-stack-subagents-body", 214.0, false, vec![]);
    assert_eq!(sub_body.style().overflow.y, Some(Overflow::Hidden));
    let _ = sub_body.into_any_element();
    let mut todo_body =
        render_section_body("composer-status-stack-todos-body", 214.0, true, vec![]);
    assert_ne!(todo_body.style().display, Some(Display::Flex));
    assert_eq!(todo_body.style().overflow.y, Some(Overflow::Scroll));
    let _ = todo_body.into_any_element();
}

#[test]
fn tray_slot_floors_prevent_starvation_and_enable_outer_scroll_only_when_crowded() {
    use crate::status_stack::layout::{TraySlots, compute_tray_budgets};
    use crate::status_stack_subagents::{
        SUBAGENT_CONTROLS_BASE_H_PX, SUBAGENT_DETAIL_TRANSCRIPT_MIN_H_PX, SUBAGENT_FEEDBACK_H_PX,
        SUBAGENT_ROW_HEIGHT_PX, subagent_body_layout, subagent_body_min,
    };
    use crate::status_stack_subagents_model::SubagentStackState;
    use std::collections::HashMap;
    use wings_protocol::core::status_stack::{
        BackgroundProcess, BackgroundState, PreviewArtifact, SessionControlGoal,
        SessionControlHeartbeat, SessionControlLoop, SessionControlSnapshot, SessionControlState,
        StatusStack, TodoItem, TodoStatus,
    };
    use wings_protocol::core::subagents::{
        SubagentControlFeedback, SubagentControlKind, SubagentControlStatus, SubagentProgress,
        SubagentStatus,
    };

    let make_live = |i: usize| SubagentProgress {
        id: format!("sa-{i}"),
        parent_id: None,
        goal: format!("Worker {i}"),
        session_id: Some(format!("sess-{i}")),
        delegation_id: None,
        model: None,
        status: SubagentStatus::Running,
        task_count: 1,
        task_index: i,
        started_at_ms: 1_000,
        updated_at_ms: 2_000,
        duration_ms: None,
        summary: None,
        current_tool: None,
        stream: vec!["running".into()],
    };
    let make_todos = |n: usize| -> Vec<TodoItem> {
        (0..n)
            .map(|i| TodoItem {
                id: format!("t-{i}"),
                content: format!("Task {i}"),
                parent: None,
                status: TodoStatus::Pending,
            })
            .collect()
    };
    let make_bg = |n: usize| -> Vec<BackgroundProcess> {
        (0..n)
            .map(|i| BackgroundProcess {
                id: format!("b-{i}"),
                title: format!("Job {i}"),
                state: BackgroundState::Running,
                exit_code: None,
                output: None,
            })
            .collect()
    };
    let make_sub = |detail: bool, with_fb: bool| {
        let mut feedback = HashMap::new();
        if with_fb {
            feedback.insert(
                "sa-0".into(),
                SubagentControlFeedback {
                    kind: SubagentControlKind::Steer,
                    status: SubagentControlStatus::Queued,
                    pending: false,
                    failed: false,
                    detail: None,
                },
            );
        }
        SubagentStackState {
            live: (0..3).map(make_live).collect(),
            expanded: true,
            selected_id: detail.then(|| "sa-0".into()),
            feedback,
            has_runtime: true,
            ..SubagentStackState::default()
        }
    };
    let make_controls = |count: usize| -> SessionControlState {
        let goal = (count >= 1).then(|| SessionControlGoal {
            title: "Ship".into(),
            status: "active".into(),
            turns_used: 1,
            max_turns: 3,
            ..SessionControlGoal::default()
        });
        let loop_ctl = (count >= 2).then(|| SessionControlLoop {
            prompt: "Poll".into(),
            status: "active".into(),
            mode: "interval".into(),
            interval_seconds: 30,
            ticks_fired: 1,
            times: 5,
            ..SessionControlLoop::default()
        });
        let heartbeat = (count >= 3).then(|| SessionControlHeartbeat {
            prompt: "Ping".into(),
            status: "active".into(),
            interval_seconds: 60,
            fire_count: 2,
            ..SessionControlHeartbeat::default()
        });
        SessionControlState::showing((count > 0).then_some(SessionControlSnapshot {
            goal,
            loop_ctl,
            heartbeat,
        }))
    };

    let theme = Theme::dark();
    let handler: ActionHandler = Rc::new(|_, _, _| {});
    let row_floor = ROW_MIN_H + SECTION_BODY_PB_PX;

    // Collapsed siblings or a single small expanded sibling still fit with pinned outer container.
    let mut with_collapsed = ComposerState {
        todos_expanded: false,
        status_stack_expanded: false,
        status_stack: StatusStack {
            todos: make_todos(4),
            background: make_bg(2),
            ..StatusStack::default()
        },
        subagents: make_sub(true, true),
        ..ComposerState::default()
    };
    for state in [with_collapsed.clone(), {
        with_collapsed.todos_expanded = true;
        with_collapsed.status_stack.background.clear();
        with_collapsed.status_stack.todos = make_todos(2);
        with_collapsed
    }] {
        let b = tray_budgets_for_state(&state);
        assert!(!b.overflows_tray);
        assert!(2.0 + b.pinned_h + b.total_body_h() <= STATUS_TRAY_MAX_HEIGHT_PX);
        let mut wrap = render_status_tray_scroll(&state, &theme, &handler);
        assert_eq!(wrap.style().overflow.y, Some(Overflow::Hidden));
        let mut content = render_status_tray_content(&state, &theme, &handler);
        assert_eq!(content.style().overflow.y, Some(Overflow::Hidden));
        assert_eq!(
            content.style().max_size.height,
            Some(px(SCROLL_MAX_H).into())
        );
        let _ = (wrap.into_any_element(), content.into_any_element());
    }

    // Crowded todos + subagents(detail + feedback) + bg + previews across 0/1/3 control rows.
    for control_rows in [0usize, 1, 3] {
        for with_fb in [false, true] {
            let crowded = ComposerState {
                todos_expanded: true,
                status_stack_expanded: true,
                status_stack: StatusStack {
                    todos: make_todos(20),
                    background: make_bg(12),
                    control: make_controls(control_rows),
                    previews: (0..8)
                        .map(|i| PreviewArtifact {
                            id: format!("p-{i}"),
                            label: format!("File {i}"),
                            target: format!("out-{i}.html"),
                            cwd: ".".into(),
                        })
                        .collect(),
                    ..StatusStack::default()
                },
                subagents: make_sub(true, with_fb),
                ..ComposerState::default()
            };
            let b = tray_budgets_for_state(&crowded);
            let want_ctl =
                SUBAGENT_CONTROLS_BASE_H_PX + if with_fb { SUBAGENT_FEEDBACK_H_PX } else { 0.0 };
            let want_sub_min = SECTION_BODY_PB_PX
                + SUBAGENT_ROW_HEIGHT_PX
                + want_ctl
                + SUBAGENT_DETAIL_TRANSCRIPT_MIN_H_PX;
            assert_eq!(subagent_body_min(&crowded.subagents), want_sub_min);
            assert!(
                b.overflows_tray,
                "expected overflow for control_rows={control_rows} fb={with_fb}"
            );
            assert!(b.pinned_h + b.total_body_h() > SCROLL_MAX_H);
            assert!(b.todos >= row_floor && b.background >= row_floor && b.previews >= row_floor);
            assert!(b.subagents >= want_sub_min);
            let lay = subagent_body_layout(&crowded.subagents, b.subagents);
            assert!(lay.list_max_h >= SUBAGENT_ROW_HEIGHT_PX);
            assert!(lay.transcript_max_h >= SUBAGENT_DETAIL_TRANSCRIPT_MIN_H_PX);
            assert_eq!(lay.detail_max_h, want_ctl + lay.transcript_max_h);
            assert!(
                lay.list_max_h + lay.detail_max_h <= (b.subagents - SECTION_BODY_PB_PX).max(0.0)
            );

            let mut wrap = render_status_tray_scroll(&crowded, &theme, &handler);
            assert_ne!(wrap.style().display, Some(Display::Flex));
            assert_eq!(wrap.style().overflow.y, Some(Overflow::Scroll));
            assert_eq!(wrap.style().max_size.height, Some(px(SCROLL_MAX_H).into()));
            let mut content = render_status_tray_content(&crowded, &theme, &handler);
            assert_eq!(content.style().max_size.height, None);
            assert_ne!(content.style().overflow.y, Some(Overflow::Hidden));
            let _ = (wrap.into_any_element(), content.into_any_element());
        }
    }

    // Subagent without detail keeps at least one row; floors are capped by desired height.
    let no_detail_sub = make_sub(false, false);
    assert_eq!(
        subagent_body_min(&no_detail_sub),
        SECTION_BODY_PB_PX + SUBAGENT_ROW_HEIGHT_PX
    );
    assert_eq!(subagent_body_min(&SubagentStackState::default()), 0.0);
    let capped = compute_tray_budgets(TraySlots {
        has_subagents: true,
        subagent_want: 30.0,
        subagent_min: 150.0,
        ..TraySlots::default()
    });
    assert!(!capped.overflows_tray);
    assert_eq!(capped.subagents, 30.0);
}
