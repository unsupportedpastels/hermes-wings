use std::rc::Rc;
use std::time::{Duration, Instant};

use super::*;
use crate::model::{ComposerState, QueuedMessageItem, record_click_actions};
use crate::status_stack::layout::is_single_tray_row;
use crate::status_stack::queue::{panel_items, render_queue_section};

fn view(left: Duration) -> DetachedHoldView {
    DetachedHoldView {
        admission_id: "a-1".into(),
        duration: Duration::from_secs(30),
        deadline: Instant::now() + left,
        check: HoldCheck::Idle,
        compact: false,
        progress: None,
        enabled: true,
    }
}

fn clicks(view: &DetachedHoldView) -> Vec<DetachedHoldVerb> {
    let handler: ActionHandler = Rc::new(|_, _, _| {});
    let theme = Theme::dark();
    let (_, actions) =
        record_click_actions(|| render_pause_row(view, Instant::now(), &theme, &handler));
    actions
        .iter()
        .filter_map(|a| match a {
            ComposerAction::ToggleQueuedExpand(id) => DetachedHoldAction::from_row_id(id),
            _ => None,
        })
        .map(|a| a.verb)
        .collect()
}

#[test]
fn countdown_has_no_controls_and_expiry_offers_all_three() {
    use DetachedHoldVerb as V;
    assert!(clicks(&view(Duration::from_secs(60))).is_empty());
    let mut v = view(Duration::ZERO);
    assert_eq!(clicks(&v), [V::CheckAgain, V::Inspect, V::Collapse]);
    v.check = HoldCheck::Checking;
    assert_eq!(clicks(&v), [V::Inspect, V::Collapse]);
    v.enabled = false;
    assert_eq!(clicks(&v), [V::Collapse]);
    v.compact = true;
    assert_eq!(clicks(&v), [V::Expand]);
}

#[test]
fn countdown_rounds_up() {
    assert_eq!(countdown_label(Duration::from_millis(28_001)), "29s");
    assert_eq!(countdown_label(Duration::from_secs(5)), "5s");
}

#[test]
fn hold_keeps_unrelated_entries_and_opens_the_tray() {
    let item = |id: &str| QueuedMessageItem {
        id: id.into(),
        ..Default::default()
    };
    let mut state = ComposerState {
        queued_messages: vec![item("a-1"), item("q-2")],
        ..Default::default()
    };
    assert_eq!(panel_items(&state).len(), 2);
    assert!(is_single_tray_row(&state));
    state.queued_messages[0].is_lost = true;
    state.queued_messages[0].detached_hold = Some(view(Duration::ZERO));
    let left: Vec<&str> = panel_items(&state).iter().map(|i| i.id.as_str()).collect();
    assert_eq!(left, ["q-2"]);
    assert!(!is_single_tray_row(&state));
    let handler: ActionHandler = Rc::new(|_, _, _| {});
    assert!(render_queue_section(&state, 80.0, &Theme::dark(), &handler).is_some());
    state.queued_messages.truncate(1);
    assert!(render_queue_section(&state, 80.0, &Theme::dark(), &handler).is_some());
}

#[test]
fn progress_body_covers_every_state() {
    let theme = Theme::dark();
    let lines = vec![
        HoldProgressLine::User("go".into()),
        HoldProgressLine::Tool {
            name: "terminal".into(),
            failed: true,
        },
    ];
    for (progress, want) in [
        (HoldProgress::Loading { request_id: 1 }, 1),
        (HoldProgress::Failed, 1),
        (HoldProgress::Ready(Vec::new().into()), 1),
        (HoldProgress::Ready(lines.into()), 2),
    ] {
        assert_eq!(progress_body(&progress, &theme).len(), want);
    }
}

#[test]
fn opaque_expand_ids_do_not_collide_with_hold_actions() {
    for raw in [
        "q-1",
        "detached-hold:check:a-1",
        "\0detached-hold:check:a-1",
        "\0row:x",
    ] {
        let row = QueuedMessageItem {
            id: raw.into(),
            preview: "line one\nline two".into(),
            can_expand: true,
            is_server_owned: true,
            ..Default::default()
        };
        let state = ComposerState {
            queue_expanded: true,
            queued_messages: vec![row],
            ..Default::default()
        };
        let handler: ActionHandler = Rc::new(|_, _, _| {});
        let (_, acts) =
            record_click_actions(|| render_queue_section(&state, 120.0, &Theme::dark(), &handler));
        let expanded = acts.into_iter().find_map(|a| match a {
            ComposerAction::ToggleQueuedExpand(id) => Some(id),
            _ => None,
        });
        let encoded = expanded.unwrap();
        assert_eq!(DetachedHoldAction::from_row_id(&encoded), None);
        assert_eq!(DetachedHoldAction::decode_queue_row_id(&encoded), raw);
    }
}
