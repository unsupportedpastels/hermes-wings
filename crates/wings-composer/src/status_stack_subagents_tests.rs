use std::collections::HashMap;
use std::rc::Rc;

use gpui::{
    CursorStyle, Display, InteractiveElement, IntoElement, Overflow, SharedString, Styled, px,
};
use wings_i18n::generated::strings as s;
use wings_protocol::core::status_stack::{
    BackgroundProcess, BackgroundState, PreviewArtifact, SessionControlGoal,
    SessionControlSnapshot, SessionControlState, StatusStack, TodoItem, TodoStatus,
};
use wings_protocol::core::subagents::{
    RosterTask, SubagentControlFeedback, SubagentControlKind, SubagentControlStatus,
    SubagentProgress, SubagentStatus, SubagentTail,
};
use wings_ui::Theme;

use super::*;
use crate::model::{ComposerState, ControlKind, StatusAction, record_click_actions};
use crate::status_stack::{
    STATUS_TRAY_HEIGHT_PX, STATUS_TRAY_MAX_HEIGHT_PX, collapsed_tray_row_count,
    has_status_stack_content, render_status_tray, render_status_tray_content,
    render_status_tray_scroll, tray_section_keys, wrap_composer_with_status_stack,
};
use crate::status_stack_subagents_model::{format_elapsed, live_subtitle};
use crate::view::render_composer;

fn make_live(id: &str, goal: &str, status: SubagentStatus, started_at_ms: i64) -> SubagentProgress {
    SubagentProgress {
        id: id.to_owned(),
        parent_id: None,
        goal: goal.to_owned(),
        session_id: Some(format!("sess-{id}")),
        delegation_id: None,
        model: None,
        status,
        task_count: 1,
        task_index: 0,
        started_at_ms,
        updated_at_ms: started_at_ms,
        duration_ms: None,
        summary: None,
        current_tool: None,
        stream: Vec::new(),
    }
}

fn noop_handler() -> ActionHandler {
    Rc::new(|_, _, _| {})
}

#[test]
fn collapsed_fifteen_subagents_keeps_single_row_height_and_plural_label() {
    assert_eq!(subagents_count_label(1), "1 Subagent");
    assert_eq!(subagents_count_label(15), "15 Subagents");
    assert_eq!(format_elapsed(0), "0s");
    assert_eq!(format_elapsed(17), "17s");
    assert_eq!(format_elapsed(59), "59s");
    assert_eq!(format_elapsed(60), "1:00");
    assert_eq!(format_elapsed(125), "2:05");
    assert_eq!(format_elapsed_ms(1_000, 5_000), "0s");
    assert_eq!(format_elapsed_ms(18_900, 1_000), "17s");

    let seeded = ComposerState {
        subagents: SubagentStackState {
            seed_count: 15,
            ..SubagentStackState::default()
        },
        ..ComposerState::default()
    };
    assert!(!seeded.subagents.expanded);
    assert_eq!(seeded.subagents.count(), 15);
    assert_eq!(collapsed_tray_row_count(&seeded), 1);
    assert!(has_status_stack_content(&seeded));

    let live_fifteen = ComposerState {
        subagents: SubagentStackState {
            live: (0..15)
                .map(|i| {
                    make_live(
                        &format!("sa-{i}"),
                        &format!("Task {i}"),
                        SubagentStatus::Running,
                        1_000,
                    )
                })
                .collect(),
            now_ms: 18_000,
            ..SubagentStackState::default()
        },
        ..ComposerState::default()
    };
    assert_eq!(live_fifteen.subagents.live_count(), 15);
    assert_eq!(live_fifteen.subagents.count(), 15);

    let handler = noop_handler();
    for theme in [Theme::dark(), Theme::light()] {
        for state in [&seeded, &live_fifteen] {
            let (mut tray, actions) = record_click_actions(|| {
                render_status_tray(state, theme.border_field(), &theme, &handler)
            });
            assert_eq!(
                tray.style().size.height,
                Some(px(STATUS_TRAY_HEIGHT_PX).into())
            );
            assert_eq!(
                actions,
                vec![ComposerAction::Subagent(SubagentAction::ToggleSection)]
            );
            let _ = tray.into_any_element();
            let _ = render_composer(state, &theme, |_, _, _| {}).into_any_element();
        }

        // Empty subagents omits section and tray.
        let empty = ComposerState::default();
        assert!(!has_status_stack_content(&empty));
        assert!(render_subagent_section(&empty.subagents, 0.0, &theme, &handler).is_none());
    }
}

#[test]
fn expanded_live_vs_seed_rows_and_non_clickable_seeds() {
    let handler = noop_handler();
    let tasks = vec![
        RosterTask {
            id: "r1".into(),
            goal: "Index workspace".into(),
            status: SubagentStatus::Running,
            started_at_ms: 2_000,
        },
        RosterTask {
            id: "r2".into(),
            goal: "   ".into(),
            status: SubagentStatus::Queued,
            started_at_ms: 0,
        },
    ];
    let padded = seed_rows(4, &tasks);
    assert_eq!(padded.len(), 4);
    assert_eq!(padded[0].goal, "Index workspace");
    assert!(!padded[0].queued);
    assert_eq!(padded[1].goal, s::STATUS_STACK_SUBAGENT);
    assert!(padded[1].queued);
    assert_eq!(padded[2].goal, s::STATUS_STACK_SUBAGENT);
    assert_eq!(padded[3].started_at_ms, 0);

    // Completed-only live list counts as 0 live and falls back to seeds.
    let seed_state = ComposerState {
        subagents: SubagentStackState {
            live: vec![make_live("done", "Finished", SubagentStatus::Completed, 0)],
            seed_count: 3,
            seed_tasks: tasks,
            expanded: true,
            now_ms: 12_000,
            has_runtime: true,
            ..SubagentStackState::default()
        },
        ..ComposerState::default()
    };
    assert_eq!(seed_state.subagents.live_count(), 0);
    assert_eq!(seed_state.subagents.count(), 3);

    let mut running = make_live("a", "Audit diff", SubagentStatus::Running, 5_000);
    running.stream.push("Checking modules".into());
    let queued = make_live("b", "Run check", SubagentStatus::Queued, 8_000);
    let completed = make_live("c", "Old job", SubagentStatus::Completed, 1_000);
    assert_eq!(live_subtitle(&running), "Checking modules");
    assert_eq!(live_subtitle(&queued), s::AGENTS_QUEUED);
    assert_eq!(
        live_subtitle(&make_live("w", "Wait", SubagentStatus::Running, 0)),
        s::AGENTS_WAITING_ACTIVITY
    );

    let mut live_state = ComposerState {
        subagents: SubagentStackState {
            live: vec![running, queued, completed],
            seed_count: 15,
            expanded: true,
            now_ms: 20_000,
            has_runtime: true,
            ..SubagentStackState::default()
        },
        ..ComposerState::default()
    };
    assert_eq!(live_state.subagents.live_count(), 2);
    assert_eq!(live_state.subagents.count(), 2);

    for theme in [Theme::dark(), Theme::light()] {
        // Seed rows emit ONLY the section toggle (no Select click handlers).
        let (mut tray, seed_actions) = record_click_actions(|| {
            render_status_tray(&seed_state, theme.border_field(), &theme, &handler)
        });
        assert_eq!(tray.style().size.height, None);
        assert_eq!(
            tray.style().max_size.height,
            Some(px(STATUS_TRAY_MAX_HEIGHT_PX).into())
        );
        assert_eq!(
            seed_actions,
            vec![ComposerAction::Subagent(SubagentAction::ToggleSection)]
        );
        let _ = tray.into_any_element();

        let (mut seed_row, row_acts) = record_click_actions(|| {
            build_seed_row(
                0,
                &padded[0],
                RowLines::of_seed(&padded[0]),
                12_000,
                theme.color(colors::UI_PURPLE),
                &theme,
                &handler,
            )
        });
        assert!(row_acts.is_empty());
        assert_ne!(
            seed_row.style().mouse_cursor,
            Some(CursorStyle::PointingHand)
        );
        let _ = seed_row.into_any_element();

        // Live rows emit Select(Some(id)) and ignore terminal items (row builders run before header `render_section`).
        let (_, live_actions) = record_click_actions(|| {
            render_status_tray(&live_state, theme.border_field(), &theme, &handler)
        });
        assert_eq!(
            live_actions,
            vec![
                ComposerAction::Subagent(SubagentAction::Select(Some("a".into()))),
                ComposerAction::Subagent(SubagentAction::Select(Some("b".into()))),
                ComposerAction::Subagent(SubagentAction::ToggleSection),
            ]
        );
    }

    // Selecting row "a" toggles its next click to Select(None) and opens detail.
    assert!(
        live_state.apply_action(ComposerAction::Subagent(SubagentAction::Select(Some(
            "a".into()
        ))))
    );
    assert!(
        !live_state.apply_action(ComposerAction::Subagent(SubagentAction::Select(Some(
            "a".into()
        ))))
    );
    let theme = Theme::dark();
    let (_, sel_actions) = record_click_actions(|| {
        render_status_tray(&live_state, theme.border_field(), &theme, &handler)
    });
    assert!(sel_actions.contains(&ComposerAction::Subagent(SubagentAction::Select(None))));
    assert!(build_subagent_detail(&live_state.subagents, &theme, &handler).is_some());

    // Deselecting closes detail.
    assert!(live_state.apply_action(ComposerAction::Subagent(SubagentAction::Select(None))));
    assert!(build_subagent_detail(&live_state.subagents, &theme, &handler).is_none());
}

#[test]
fn inline_detail_gating_controls_feedback_and_transcript() {
    let handler = noop_handler();
    let live = make_live("sa-1", "Inspect trace", SubagentStatus::Running, 1_000);
    let mut sub = SubagentStackState {
        live: vec![
            live.clone(),
            make_live("done", "Done", SubagentStatus::Completed, 0),
        ],
        expanded: true,
        selected_id: Some("sa-1".into()),
        has_runtime: false,
        now_ms: 9_000,
        ..SubagentStackState::default()
    };

    for theme in [Theme::dark(), Theme::light()] {
        // Hidden without runtime.
        assert!(build_subagent_detail(&sub, &theme, &handler).is_none());

        // Hidden when selected_id points to a completed or unknown row.
        sub.has_runtime = true;
        sub.selected_id = Some("done".into());
        assert!(build_subagent_detail(&sub, &theme, &handler).is_none());
        sub.selected_id = Some("missing".into());
        assert!(build_subagent_detail(&sub, &theme, &handler).is_none());

        // Empty/whitespace draft disables Steer while Stop emits Interrupt.
        sub.selected_id = Some("sa-1".into());
        sub.drafts.clear();
        let (detail_opt, acts) =
            record_click_actions(|| build_subagent_detail(&sub, &theme, &handler));
        assert!(detail_opt.is_some());
        assert_eq!(
            acts,
            vec![ComposerAction::Subagent(SubagentAction::Interrupt(
                "sa-1".into()
            ))]
        );
        sub.drafts.insert("sa-1".into(), "   ".into());
        let (_, ws_acts) = record_click_actions(|| build_subagent_detail(&sub, &theme, &handler));
        assert_eq!(
            ws_acts,
            vec![ComposerAction::Subagent(SubagentAction::Interrupt(
                "sa-1".into()
            ))]
        );

        // Non-empty draft enables Steer + Stop.
        sub.drafts.insert("sa-1".into(), "Focus on line 42".into());
        let (_, both_acts) = record_click_actions(|| build_subagent_detail(&sub, &theme, &handler));
        assert_eq!(
            both_acts,
            vec![
                ComposerAction::Subagent(SubagentAction::Steer("sa-1".into())),
                ComposerAction::Subagent(SubagentAction::Interrupt("sa-1".into())),
            ]
        );

        // Pending disables both Steer and Stop.
        sub.feedback.insert(
            "sa-1".into(),
            SubagentControlFeedback {
                kind: SubagentControlKind::Steer,
                status: SubagentControlStatus::Pending,
                pending: true,
                failed: false,
                detail: None,
            },
        );
        assert_eq!(feedback_copy(&sub.feedback["sa-1"]), None);
        let (_, pending_acts) =
            record_click_actions(|| build_subagent_detail(&sub, &theme, &handler));
        assert!(pending_acts.is_empty());

        // Feedback copy & transcript variants render without panic.
        for (status, failed, want) in [
            (SubagentControlStatus::Queued, false, s::AGENTS_STEER_QUEUED),
            (
                SubagentControlStatus::StopRequested,
                false,
                s::AGENTS_STOP_REQUESTED,
            ),
            (
                SubagentControlStatus::Rejected,
                true,
                s::AGENTS_REQUEST_REJECTED,
            ),
        ] {
            let fb = SubagentControlFeedback {
                kind: SubagentControlKind::Steer,
                status,
                pending: false,
                failed,
                detail: None,
            };
            assert_eq!(feedback_copy(&fb), Some(want));
            sub.feedback.insert("sa-1".into(), fb);
            for tail in [
                None,
                Some(SubagentTail {
                    available: false,
                    text: String::new(),
                    truncated: false,
                }),
                Some(SubagentTail {
                    available: true,
                    text: "line 1\nline 2".into(),
                    truncated: true,
                }),
            ] {
                sub.tails = tail
                    .map(|t| HashMap::from([("sa-1".to_owned(), t)]))
                    .unwrap_or_default();
                let mut inner = build_subagent_detail_inner(&live, &sub, &theme);
                assert_eq!(
                    inner.style().padding.left,
                    Some(px(SUBAGENT_DETAIL_PL_PX).into())
                );
                let _ = inner.into_any_element();
                let _ =
                    build_steer_input_box("hi", false, true, None, None, &theme).into_any_element();
                let _ =
                    build_steer_input_box("", true, false, None, None, &theme).into_any_element();
            }
        }
        sub.feedback.clear();
        sub.has_runtime = false;
    }
}

#[test]
fn steer_draft_state_transitions() {
    let mut state = ComposerState::default();
    assert!(
        !state.apply_action(ComposerAction::Subagent(SubagentAction::SetDraft(
            "s1".into(),
            String::new()
        )))
    );
    assert!(
        state.apply_action(ComposerAction::Subagent(SubagentAction::SetDraft(
            "s1".into(),
            "go".into()
        )))
    );
    assert!(
        !state.apply_action(ComposerAction::Subagent(SubagentAction::SetDraft(
            "s1".into(),
            "go".into()
        )))
    );
    assert!(!state.apply_action(ComposerAction::Subagent(SubagentAction::Steer("s1".into()))));
    assert!(
        !state.apply_action(ComposerAction::Subagent(SubagentAction::Interrupt(
            "s1".into()
        )))
    );
    assert!(
        state.apply_action(ComposerAction::Subagent(SubagentAction::SetDraft(
            "s1".into(),
            String::new()
        )))
    );
    assert!(!state.subagents.drafts.contains_key("s1"));
}

#[test]
fn independent_disclosure_preserves_subagents_and_drawer_state() {
    let mut state = ComposerState {
        background_task_count: 1,
        subagents: SubagentStackState {
            live: vec![make_live("s1", "Work", SubagentStatus::Running, 0)],
            ..SubagentStackState::default()
        },
        ..ComposerState::default()
    };
    assert!(state.todos_expanded);
    assert!(!state.status_stack_expanded);
    assert!(!state.subagents.expanded);
    assert!(state.status_drawer_open);

    assert!(state.apply_action(ComposerAction::Subagent(SubagentAction::ToggleSection)));
    assert!(state.subagents.expanded && !state.status_stack_expanded && state.todos_expanded);

    assert!(
        state.apply_action(ComposerAction::Subagent(SubagentAction::Select(Some(
            "s1".into()
        ))))
    );
    assert!(state.apply_action(ComposerAction::ToggleStatusDrawer));
    assert!(!state.status_drawer_open);
    assert!(state.subagents.expanded);
    assert_eq!(state.subagents.selected_id.as_deref(), Some("s1"));

    // Closed drawer hides tray and leaves only the seam grip handler.
    let theme = Theme::dark();
    let handler = noop_handler();
    let (_, closed_acts) = record_click_actions(|| {
        wrap_composer_with_status_stack(
            div(),
            960.0,
            &state,
            theme.border_field(),
            &theme,
            &handler,
        )
    });
    assert_eq!(closed_acts, vec![ComposerAction::ToggleStatusDrawer]);

    assert!(state.apply_action(ComposerAction::ToggleStatusDrawer));
    assert!(state.status_drawer_open && state.subagents.expanded);

    assert!(state.apply_action(ComposerAction::ToggleStatusStack));
    assert!(state.status_stack_expanded && state.subagents.expanded && state.todos_expanded);
    assert!(state.apply_action(ComposerAction::ToggleTodos));
    assert!(!state.todos_expanded && state.status_stack_expanded && state.subagents.expanded);
}

#[test]
fn tray_group_order_matches_desktop() {
    let todo = TodoItem {
        id: "t1".into(),
        content: "Plan".into(),
        parent: None,
        status: TodoStatus::InProgress,
    };
    let bg = BackgroundProcess {
        id: "b1".into(),
        title: "Watch".into(),
        state: BackgroundState::Running,
        exit_code: None,
        output: None,
    };
    let control = SessionControlState::showing(Some(SessionControlSnapshot {
        goal: Some(SessionControlGoal {
            title: "Goal".into(),
            status: "active".into(),
            turns_used: 1,
            max_turns: 3,
            ..SessionControlGoal::default()
        }),
        loop_ctl: None,
        heartbeat: None,
    }));
    let preview = PreviewArtifact {
        id: "p1".into(),
        label: "Report".into(),
        target: "report.html".into(),
        cwd: ".".into(),
    };

    let live_todos = ComposerState {
        status_stack: StatusStack {
            todos: vec![todo.clone()],
            retained_todos: vec![todo.clone()],
            background: vec![bg.clone()],
            control: control.clone(),
            previews: vec![preview.clone()],
            ..StatusStack::default()
        },
        subagents: SubagentStackState {
            seed_count: 2,
            ..SubagentStackState::default()
        },
        ..ComposerState::default()
    };
    assert_eq!(
        tray_section_keys(&live_todos),
        vec!["control", "todo", "subagent", "background", "preview"]
    );
    let theme = Theme::dark();
    let handler = noop_handler();
    let (_, live_acts) =
        record_click_actions(|| render_status_tray_content(&live_todos, &theme, &handler));
    assert_eq!(
        live_acts,
        vec![
            ComposerAction::Status(StatusAction::Toggle(ControlKind::Goal)),
            ComposerAction::ToggleTodos,
            ComposerAction::Subagent(SubagentAction::ToggleSection),
            ComposerAction::ToggleStatusStack,
        ]
    );

    let retained = ComposerState {
        status_stack: StatusStack {
            retained_todos: vec![todo],
            background: vec![bg],
            control,
            previews: vec![preview],
            ..StatusStack::default()
        },
        subagents: SubagentStackState {
            seed_count: 2,
            ..SubagentStackState::default()
        },
        ..ComposerState::default()
    };
    assert_eq!(
        tray_section_keys(&retained),
        vec![
            "control",
            "subagent",
            "background",
            "retained-todo",
            "preview"
        ]
    );
    let (_, retained_acts) =
        record_click_actions(|| render_status_tray_content(&retained, &theme, &handler));
    assert_eq!(
        retained_acts,
        vec![
            ComposerAction::Status(StatusAction::Toggle(ControlKind::Goal)),
            ComposerAction::Subagent(SubagentAction::ToggleSection),
            ComposerAction::ToggleStatusStack,
            ComposerAction::ToggleStatusStack,
        ]
    );
}

#[test]
fn static_group_names_and_block_scroll_invariants() {
    let handler = noop_handler();
    let theme = Theme::dark();
    let sub = SubagentStackState {
        live: vec![make_live("x", "One", SubagentStatus::Running, 0)],
        expanded: true,
        selected_id: Some("x".into()),
        has_runtime: true,
        ..SubagentStackState::default()
    };
    let mut row_a = build_live_row(
        0,
        &sub.live[0],
        &sub,
        theme.color(colors::UI_PURPLE),
        &theme,
        &handler,
    );
    let mut row_b = build_live_row(
        1,
        &sub.live[0],
        &sub,
        theme.color(colors::UI_PURPLE),
        &theme,
        &handler,
    );
    let g_a = row_group_name();
    let g_b = row_group_name();
    assert_eq!(g_a, SharedString::new_static(SUBAGENT_ROW_GROUP));
    assert!(std::ptr::eq(g_a.as_ptr(), g_b.as_ptr()));
    assert_ne!(
        row_a.interactivity().element_id,
        row_b.interactivity().element_id
    );
    let _ = (row_a.into_any_element(), row_b.into_any_element());

    let cap = SUBAGENT_SCROLL_MAX_H_PX;
    let mut list = build_subagent_list(&sub, cap, theme.color(colors::UI_PURPLE), &theme, &handler);
    assert_ne!(list.style().display, Some(Display::Flex));
    assert_eq!(list.style().overflow.y, Some(Overflow::Scroll));
    assert_eq!(list.style().min_size.height, Some(px(0.0).into()));
    assert_eq!(
        list.style().max_size.height,
        Some(px(SUBAGENT_SCROLL_MAX_H_PX).into())
    );
    let _ = list.into_any_element();

    let lay = subagent_body_layout(&sub, SUBAGENT_DEFAULT_BODY_MAX_H_PX);
    let mut detail = build_subagent_detail(&sub, &theme, &handler).expect("detail");
    assert_eq!(detail.style().display, Some(Display::Flex));
    assert_eq!(detail.style().overflow.y, Some(Overflow::Hidden));
    assert_eq!(
        detail.style().max_size.height,
        Some(px(lay.detail_max_h).into())
    );
    let mut vp = build_subagent_transcript_scroll(&sub.live[0], &sub, lay.transcript_max_h, &theme);
    assert_ne!(vp.style().display, Some(Display::Flex));
    assert_eq!(vp.style().overflow.y, Some(Overflow::Scroll));
    assert_eq!(vp.style().min_size.height, Some(px(0.0).into()));
    assert_eq!(
        vp.style().max_size.height,
        Some(px(lay.transcript_max_h).into())
    );
    let _ = (detail.into_any_element(), vp.into_any_element());

    let state = ComposerState {
        subagents: sub,
        ..ComposerState::default()
    };
    let mut tray_scroll = render_status_tray_scroll(&state, &theme, &handler);
    assert_eq!(tray_scroll.style().display, Some(Display::Flex));
    assert_eq!(tray_scroll.style().overflow.y, Some(Overflow::Hidden));
    let _ = tray_scroll.into_any_element();

    for src in [
        include_str!("status_stack.rs"),
        include_str!("status_stack_layout.rs"),
        include_str!("status_stack_subagents.rs"),
    ] {
        assert!(!src.contains(".group(format!("), "dynamic group forbidden");
        assert!(
            !src.contains(".group(SharedString::from("),
            "owned group forbidden"
        );
        let parts: Vec<&str> = src.split("overflow_y_scroll()").collect();
        for chunk in parts.iter().take(parts.len().saturating_sub(1)) {
            let tail: String = chunk
                .chars()
                .rev()
                .take(180)
                .collect::<String>()
                .chars()
                .rev()
                .collect();
            let stmt = tail.rsplit_once(';').map_or(tail.as_str(), |(_, s)| s);
            assert!(
                !stmt.contains(".flex_col()"),
                "flex_col on overflow_y_scroll container: {stmt}"
            );
        }
    }
}
