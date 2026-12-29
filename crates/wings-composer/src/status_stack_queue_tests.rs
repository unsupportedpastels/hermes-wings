use std::rc::Rc;

use gpui::{Display, InteractiveElement, IntoElement, Overflow, Styled, px};
use wings_i18n::generated::strings as s;
use wings_protocol::core::status_stack::{
    BackgroundProcess, BackgroundState, PreviewArtifact, StatusStack, TodoItem, TodoStatus,
};
use wings_ui::Theme;

use crate::model::{
    ActionHandler, ComposerAction, ComposerState, QueueUiState, QueuedMessageItem,
    record_click_actions,
};
use crate::status_stack::layout::{TraySlots, compute_tray_budgets};
use crate::status_stack::{
    ROW_MIN_H, SCROLL_MAX_H, SECTION_BODY_PB_PX, STATUS_TRAY_HEIGHT_PX, STATUS_TRAY_MAX_HEIGHT_PX,
    has_status_stack_content, render_section_body, render_status_tray, render_status_tray_content,
    render_status_tray_scroll, tray_budgets_for_state, tray_section_keys,
};
use crate::view::render_composer;

use super::{
    QUEUE_BODY_ID, attachment_count_label, queue_paused_label, queue_section_label,
    render_queue_row, render_queue_section, single_line_preview,
};

fn noop_handler() -> ActionHandler {
    Rc::new(|_, _, _| {})
}

fn item(id: &str, preview: &str, attachment_count: usize, can_steer: bool) -> QueuedMessageItem {
    QueuedMessageItem {
        id: id.into(),
        preview: preview.into(),
        attachment_count,
        can_steer,
        ..QueuedMessageItem::default()
    }
}

#[test]
fn labels_and_preview_normalization_use_i18n_fallbacks() {
    assert_eq!(queue_section_label(1), "1 Queued");
    assert_eq!(queue_section_label(4), "4 Queued");
    assert_eq!(attachment_count_label(0), None);
    assert_eq!(attachment_count_label(1).as_deref(), Some("1 attachment"));
    assert_eq!(attachment_count_label(3).as_deref(), Some("3 attachments"));
    assert_eq!(
        single_line_preview("  first line\n\tsecond   line  ", 0),
        "first line second line"
    );
    assert_eq!(single_line_preview("  \n ", 2), s::COMPOSER_ATTACHMENT_ONLY);
    assert_eq!(single_line_preview("", 0), s::COMPOSER_EMPTY_TURN);
}

#[test]
fn queue_enables_tray_toggles_and_removes_locally() {
    let mut state = ComposerState::default();
    assert!(!state.queue_expanded);
    assert!(!has_status_stack_content(&state));
    assert!(render_queue_section(&state, 120.0, &Theme::dark(), &noop_handler()).is_none());

    state.queued_messages = vec![item("q-1", "Follow up", 0, true), item("q-2", "", 2, false)];
    assert!(has_status_stack_content(&state));

    // Composer wraps in the status dock even when show_status_grip is false.
    let handler = noop_handler();
    for theme in [Theme::dark(), Theme::light()] {
        let mut dock = render_composer(&state, &theme, |_, _, _| {});
        assert_eq!(dock.style().background, None);
        let _ = dock.into_any_element();

        // Collapsed single-section queue tray stays 26px tall.
        let mut collapsed = render_status_tray(&state, theme.border_field(), &theme, &handler);
        assert_eq!(
            collapsed.style().size.height,
            Some(px(STATUS_TRAY_HEIGHT_PX).into())
        );
        let _ = collapsed.into_any_element();
    }

    assert!(state.apply_action(ComposerAction::ToggleQueueSection));
    assert!(state.queue_expanded);
    let mut expanded = render_status_tray(
        &state,
        Theme::dark().border_field(),
        &Theme::dark(),
        &handler,
    );
    assert_eq!(expanded.style().size.height, None);
    let _ = expanded.into_any_element();

    assert!(state.apply_action(ComposerAction::ToggleQueueSection));
    assert!(!state.queue_expanded);

    // Host-owned send/steer actions do not mutate composer state directly.
    assert!(!state.apply_action(ComposerAction::SendQueuedNow("q-1".into())));
    assert!(!state.apply_action(ComposerAction::SteerQueuedMessage("q-1".into())));
    assert_eq!(state.queued_messages.len(), 2);

    // RemoveQueuedMessage deletes only the matching entry.
    assert!(!state.apply_action(ComposerAction::RemoveQueuedMessage("missing".into())));
    assert!(state.apply_action(ComposerAction::RemoveQueuedMessage("q-1".into())));
    assert_eq!(state.queued_messages.len(), 1);
    assert_eq!(state.queued_messages[0].id, "q-2");
    assert!(has_status_stack_content(&state));
    assert!(state.apply_action(ComposerAction::RemoveQueuedMessage("q-2".into())));
    assert!(!has_status_stack_content(&state));
}

#[test]
fn row_actions_gate_steer_and_unique_element_ids() {
    let theme = Theme::dark();
    let handler = noop_handler();
    let state = ComposerState {
        busy: true,
        queue_expanded: true,
        queued_messages: vec![
            item("q-1", "Steerable prompt", 0, true),
            item("q-2", "Attached prompt", 1, false),
        ],
        ..ComposerState::default()
    };
    let (_, acts) = record_click_actions(|| render_queue_section(&state, 120.0, &theme, &handler));
    assert_eq!(
        acts,
        vec![
            ComposerAction::RemoveQueuedMessage("q-1".into()),
            ComposerAction::EditQueuedMessage("q-1".into()),
            ComposerAction::SteerQueuedMessage("q-1".into()),
            ComposerAction::SendQueuedNow("q-1".into()),
            ComposerAction::RemoveQueuedMessage("q-2".into()),
            ComposerAction::EditQueuedMessage("q-2".into()),
            ComposerAction::SendQueuedNow("q-2".into()),
            ComposerAction::ToggleQueueSection,
        ]
    );

    // When idle, Steer is omitted even if can_steer is true on the item.
    let idle = ComposerState {
        busy: false,
        ..state
    };
    let (_, idle_acts) =
        record_click_actions(|| render_queue_section(&idle, 120.0, &theme, &handler));
    assert!(
        idle_acts
            .iter()
            .all(|a| !matches!(a, ComposerAction::SteerQueuedMessage(_)))
    );

    // Duplicate item ids still receive distinct element ids via row index.
    let dup = item("same", "Dup", 0, false);
    let mut r0 = render_queue_row(0, &dup, false, false, &theme, &handler);
    let mut r1 = render_queue_row(1, &dup, false, false, &theme, &handler);
    assert_ne!(r0.interactivity().element_id, r1.interactivity().element_id);
    let _ = (r0.into_any_element(), r1.into_any_element());
}

#[test]
fn tray_order_layout_floor_and_block_scroll_invariants() {
    let handler = noop_handler();
    let theme = Theme::dark();
    let row_floor = ROW_MIN_H + SECTION_BODY_PB_PX;

    let mut state = ComposerState {
        todos_expanded: true,
        status_stack_expanded: true,
        queue_expanded: true,
        queued_messages: (0..10)
            .map(|i| item(&format!("q-{i}"), &format!("Queued {i}"), 0, false))
            .collect(),
        status_stack: StatusStack {
            todos: (0..15)
                .map(|i| TodoItem {
                    id: format!("t-{i}"),
                    content: format!("Task {i}"),
                    parent: None,
                    status: TodoStatus::Pending,
                })
                .collect(),
            background: (0..8)
                .map(|i| BackgroundProcess {
                    id: format!("b-{i}"),
                    title: format!("Job {i}"),
                    state: BackgroundState::Running,
                    exit_code: None,
                    output: None,
                })
                .collect(),
            previews: (0..4)
                .map(|i| PreviewArtifact {
                    id: format!("p-{i}"),
                    label: format!("Out {i}"),
                    target: format!("out-{i}.html"),
                    cwd: ".".into(),
                })
                .collect(),
            ..StatusStack::default()
        },
        ..ComposerState::default()
    };
    // Matches Desktop status-stack/index.tsx:353-361 (queue after retained-todo, before preview).
    assert_eq!(
        tray_section_keys(&state),
        vec!["todo", "background", "queue", "preview"]
    );

    let b = tray_budgets_for_state(&state);
    assert_eq!(b.pinned_h, 3.0 * ROW_MIN_H);
    assert!(b.queue >= row_floor);
    assert!(2.0 + b.pinned_h + b.total_body_h() <= STATUS_TRAY_MAX_HEIGHT_PX);

    // Block-layout scroll body (never Display::Flex on overflow_y_scroll()).
    let mut body = render_section_body(QUEUE_BODY_ID, b.queue, true, vec![]);
    assert_ne!(body.style().display, Some(Display::Flex));
    assert_eq!(body.style().overflow.y, Some(Overflow::Scroll));
    let _ = body.into_any_element();

    // Collapsed queue reserves header only (body budget 0).
    state.queue_expanded = false;
    let collapsed_b = tray_budgets_for_state(&state);
    assert_eq!(collapsed_b.pinned_h, 3.0 * ROW_MIN_H);
    assert_eq!(collapsed_b.queue, 0.0);

    // Overflowing floors switch outer scroll wrapper to block-layout scroll while keeping queue floor.
    let overflow = compute_tray_budgets(TraySlots {
        control_rows: 3,
        has_live_todos: true,
        live_todo_rows: 10,
        has_subagents: true,
        subagent_want: 120.0,
        subagent_min: 100.0,
        has_bg: true,
        bg_rows: 10,
        has_queue: true,
        queue_rows: 10,
        preview_rows: 5,
        ..TraySlots::default()
    });
    assert!(overflow.overflows_tray);
    assert!(overflow.queue >= row_floor);
    assert!(overflow.pinned_h + overflow.total_body_h() > SCROLL_MAX_H);

    // Sole expanded queue stays pinned inside SCROLL_MAX_H without outer scroll.
    let sole = ComposerState {
        queue_expanded: true,
        queued_messages: state.queued_messages,
        ..ComposerState::default()
    };
    let sb = tray_budgets_for_state(&sole);
    assert!(!sb.overflows_tray);
    assert_eq!(sb.pinned_h, ROW_MIN_H);
    assert_eq!(sb.queue, SCROLL_MAX_H - ROW_MIN_H);
    let mut wrap = render_status_tray_scroll(&sole, &theme, &handler);
    assert_eq!(wrap.style().overflow.y, Some(Overflow::Hidden));
    let (_, acts) = record_click_actions(|| render_status_tray_content(&sole, &theme, &handler));
    assert_eq!(acts.last(), Some(&ComposerAction::ToggleQueueSection));
    let collapsed_sole = ComposerState {
        queue_expanded: false,
        ..sole
    };
    let (_, collapsed_acts) =
        record_click_actions(|| render_status_tray_content(&collapsed_sole, &theme, &handler));
    assert_eq!(collapsed_acts, vec![ComposerAction::ToggleQueueSection]);
    let _ = wrap.into_any_element();
}

#[test]
fn queue_edit_lock_paused_resume_and_expand_actions() {
    let theme = Theme::dark();
    let handler = noop_handler();
    assert_eq!(queue_paused_label(2), "2 Queued — paused");

    let mut q_edit = item("q-1", "Line one\nLine two", 0, true);
    q_edit.is_editing = true;
    q_edit.can_expand = true;
    let q_other = item("q-2", "Other", 0, true);
    let mut q_steering = item("q-3", "Steering", 0, false);
    q_steering.is_steering = true;

    let state = ComposerState {
        busy: true,
        queue_expanded: true,
        queue_ui: QueueUiState {
            editing_id: Some("q-1".into()),
            parked: true,
            paused: true,
            can_steer_draft: true,
            card_waiting: false,
            full: false,
            waiting: Vec::new(),
            ..QueueUiState::default()
        },
        queued_messages: vec![q_edit, q_other, q_steering],
        ..ComposerState::default()
    };
    let (_, acts) = record_click_actions(|| render_queue_section(&state, 120.0, &theme, &handler));
    assert!(acts.contains(&ComposerAction::ToggleQueuedExpand("q-1".into())));
    assert!(acts.contains(&ComposerAction::EditQueuedMessage("q-1".into())));
    // Active edited row disables its own Steer and SendNow.
    assert!(!acts.contains(&ComposerAction::SteerQueuedMessage("q-1".into())));
    assert!(!acts.contains(&ComposerAction::SendQueuedNow("q-1".into())));
    // Non-edited row disables Edit while another row is being edited, keeps Steer/SendNow.
    assert!(!acts.contains(&ComposerAction::EditQueuedMessage("q-2".into())));
    assert!(acts.contains(&ComposerAction::SteerQueuedMessage("q-2".into())));
    assert!(acts.contains(&ComposerAction::SendQueuedNow("q-2".into())));
    // Steering row disables Edit, Steer, and SendNow.
    assert!(!acts.contains(&ComposerAction::EditQueuedMessage("q-3".into())));
    assert!(!acts.contains(&ComposerAction::SteerQueuedMessage("q-3".into())));
    assert!(!acts.contains(&ComposerAction::SendQueuedNow("q-3".into())));
    // Parked header exposes Resume accessory alongside ToggleQueueSection.
    assert!(acts.contains(&ComposerAction::ResumeQueue));
    assert!(acts.contains(&ComposerAction::ToggleQueueSection));
}

#[test]
fn a_slow_plugin_offers_a_single_send_and_cancel_even_when_collapsed() {
    let mut state = ComposerState {
        queue_ui: QueueUiState {
            waiting: vec!["first".into(), "second".into()],
            skip_plugins: Some("first".into()),
            ..QueueUiState::default()
        },
        queued_messages: vec![
            item("first", "one", 0, false),
            item("second", "two", 0, false),
        ],
        ..ComposerState::default()
    };
    let actions = |state: &ComposerState| {
        record_click_actions(|| render_queue_section(state, 120.0, &Theme::dark(), &noop_handler()))
            .1
    };
    let send = |id: &str| ComposerAction::SendWithoutPlugins(7, id.into());
    assert!(!actions(&state).contains(&send("first")));
    state.queue_ui.plugin_delay = Some((7, "Filter".into()));
    for expanded in [false, true] {
        state.queue_expanded = expanded;
        let buttons = actions(&state);
        assert!(buttons.contains(&send("first")) && !buttons.contains(&send("second")));
        for id in ["first", "second"] {
            assert!(buttons.contains(&ComposerAction::RemoveQueuedMessage(id.into())));
        }
    }
}

#[test]
fn busy_toolbar_buttons_and_queued_edit_banner_visibility_matrix() {
    let theme = Theme::dark();
    let collect = |state: &ComposerState| {
        let (_, acts) = record_click_actions(|| render_composer(state, &theme, |_, _, _| {}));
        acts
    };

    // Idle composer renders neither Steer nor Queue ghost button.
    let idle = ComposerState {
        text: "hello".into(),
        ..ComposerState::default()
    };
    let idle_acts = collect(&idle);
    assert!(!idle_acts.contains(&ComposerAction::SteerDraft));
    assert!(!idle_acts.contains(&ComposerAction::QueueDraft));
    assert!(idle_acts.contains(&ComposerAction::Submit));

    // Busy with payload and can_steer_draft shows Steer, Queue, and Stop.
    let mut busy = ComposerState {
        busy: true,
        text: "follow up".into(),
        queue_ui: QueueUiState {
            can_steer_draft: true,
            ..QueueUiState::default()
        },
        ..ComposerState::default()
    };
    let acts = collect(&busy);
    assert!(acts.contains(&ComposerAction::SteerDraft));
    assert!(acts.contains(&ComposerAction::QueueDraft));
    assert!(acts.contains(&ComposerAction::Stop));

    // Hides Steer when !can_steer_draft; hides Queue when card_waiting; keeps Queue mounted when
    // full (Desktop `portal-actions.tsx:109`; clicking reports `QUEUE_FULL_ERROR`).
    busy.queue_ui.can_steer_draft = false;
    let acts = collect(&busy);
    assert!(!acts.contains(&ComposerAction::SteerDraft));
    assert!(acts.contains(&ComposerAction::QueueDraft));
    busy.queue_ui.card_waiting = true;
    assert!(!collect(&busy).contains(&ComposerAction::QueueDraft));
    busy.queue_ui.card_waiting = false;
    busy.queue_ui.full = true;
    assert!(collect(&busy).contains(&ComposerAction::QueueDraft));
    busy.queue_ui.full = false;

    // Empty busy draft hides both Steer and Queue while keeping Stop.
    busy.text = "   ".into();
    busy.queue_ui.can_steer_draft = true;
    let acts = collect(&busy);
    assert!(!acts.contains(&ComposerAction::SteerDraft));
    assert!(!acts.contains(&ComposerAction::QueueDraft));
    assert!(acts.contains(&ComposerAction::Stop));

    // Editing a queued turn hides Steer/Queue ghost buttons and mounts QueuedEditBanner.
    busy.text = "edited".into();
    busy.queue_ui.editing_id = Some("q-1".into());
    let acts = collect(&busy);
    assert!(!acts.contains(&ComposerAction::SteerDraft));
    assert!(!acts.contains(&ComposerAction::QueueDraft));
    assert!(acts.contains(&ComposerAction::Stop));
    assert!(acts.contains(&ComposerAction::CancelQueuedEdit));
    assert!(acts.contains(&ComposerAction::SaveQueuedEdit));

    // send_disabled hides Steer/Queue even with payload.
    busy.queue_ui.editing_id = None;
    busy.send_disabled = true;
    let acts = collect(&busy);
    assert!(!acts.contains(&ComposerAction::SteerDraft));
    assert!(!acts.contains(&ComposerAction::QueueDraft));
    assert!(acts.contains(&ComposerAction::Stop));

    // Submit gate distinguishes fixture vs live busy/edit/empty-drain.
    let mut gate = ComposerState::default();
    assert!(!gate.can_submit() && !gate.can_dispatch_submit());
    gate.busy = true;
    gate.text = "hi".into();
    assert!(!gate.can_submit() && gate.can_dispatch_submit());
    gate.text.clear();
    gate.queued_messages.push(item("q", "next", 0, true));
    assert!(!gate.can_submit() && gate.can_dispatch_submit());
    gate.queued_messages.clear();
    gate.queue_ui.editing_id = Some("q".into());
    assert!(!gate.can_submit() && gate.can_dispatch_submit());
    gate.send_disabled = true;
    assert!(!gate.can_dispatch_submit());
}

#[test]
fn server_owned_rows_hide_send_now_gate_edit_and_show_lost_when_collapsed() {
    let theme = Theme::dark();
    let handler = noop_handler();

    let mut srv_full = item("s-1", "Server editable+steerable", 0, true);
    srv_full.is_server_owned = true;
    srv_full.can_replace = true;

    let mut srv_plain = item("s-2", "Server read-only", 0, false);
    srv_plain.is_server_owned = true;

    let mut srv_lost = item("s-lost", "Lost during restart", 0, false);
    srv_lost.is_server_owned = true;
    srv_lost.is_lost = true;

    let local = item("l-1", "Local row", 0, false);

    // Expanded: SendNow appears ONLY on local row; Edit appears on srv_full + local, not srv_plain/srv_lost.
    let expanded = ComposerState {
        busy: true,
        queue_expanded: true,
        queued_messages: vec![srv_full, srv_plain, srv_lost, local],
        ..ComposerState::default()
    };
    let (_, acts) =
        record_click_actions(|| render_queue_section(&expanded, 160.0, &theme, &handler));
    assert!(acts.contains(&ComposerAction::EditQueuedMessage("s-1".into())));
    assert!(acts.contains(&ComposerAction::SteerQueuedMessage("s-1".into())));
    assert!(!acts.contains(&ComposerAction::SendQueuedNow("s-1".into())));
    assert!(acts.contains(&ComposerAction::RemoveQueuedMessage("s-1".into())));

    assert!(!acts.contains(&ComposerAction::EditQueuedMessage("s-2".into())));
    assert!(!acts.contains(&ComposerAction::SteerQueuedMessage("s-2".into())));
    assert!(!acts.contains(&ComposerAction::SendQueuedNow("s-2".into())));

    assert!(!acts.contains(&ComposerAction::EditQueuedMessage("s-lost".into())));
    assert!(!acts.contains(&ComposerAction::SteerQueuedMessage("s-lost".into())));
    assert!(!acts.contains(&ComposerAction::SendQueuedNow("s-lost".into())));
    assert!(acts.contains(&ComposerAction::RemoveQueuedMessage("s-lost".into())));

    assert!(acts.contains(&ComposerAction::EditQueuedMessage("l-1".into())));
    assert!(acts.contains(&ComposerAction::SendQueuedNow("l-1".into())));

    // Collapsed: lost row still renders its Discard action and tray does not clamp to 26px.
    let collapsed = ComposerState {
        queue_expanded: false,
        ..expanded
    };
    let (_, c_acts) =
        record_click_actions(|| render_queue_section(&collapsed, 0.0, &theme, &handler));
    assert!(c_acts.contains(&ComposerAction::ToggleQueueSection));
    assert!(c_acts.contains(&ComposerAction::RemoveQueuedMessage("s-lost".into())));
    assert!(!c_acts.contains(&ComposerAction::EditQueuedMessage("s-1".into())));
    assert!(!c_acts.contains(&ComposerAction::SendQueuedNow("l-1".into())));

    let mut tray = render_status_tray(&collapsed, theme.border_field(), &theme, &handler);
    assert_eq!(tray.style().size.height, None);
    let _ = tray.into_any_element();
}
