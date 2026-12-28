use std::rc::Rc;

use gpui::{InteractiveElement, IntoElement};
use wings_protocol::core::queue::detached_hold::state::DetachedHoldAction;
use wings_ui::Theme;

use super::*;
use crate::model::{ComposerAction as CA, ComposerState, record_click_actions};

fn noop() -> ActionHandler {
    Rc::new(|_, _, _| {})
}

fn bg(id: &str, state: BackgroundState, exit_code: Option<i64>) -> BackgroundProcess {
    BackgroundProcess {
        id: id.into(),
        title: format!("job {id}"),
        state,
        exit_code,
        output: None,
    }
}

fn preview(id: &str, target: &str) -> PreviewArtifact {
    PreviewArtifact {
        id: id.into(),
        label: format!("pv {id}"),
        target: target.into(),
        cwd: ".".into(),
    }
}

#[test]
fn bg_and_preview_rows_bind_stop_and_dismiss_only_when_interactive() {
    let handler = noop();
    for theme in [Theme::dark(), Theme::light()] {
        let run = bg("p:1", BackgroundState::Running, None);
        let done = bg("p-2", BackgroundState::Done, Some(0));
        let fail = bg("p-3", BackgroundState::Failed, Some(137));
        let blank = bg("   ", BackgroundState::Running, None);
        let pv = preview("pv/1", "http://127.0.0.1:4173");

        let (_, off_acts) = record_click_actions(|| {
            let _ = render_bg_row(0, &run, false, &theme, &handler).into_any_element();
            let _ = render_bg_row(1, &done, false, &theme, &handler).into_any_element();
            let _ = render_preview_row(0, &pv, false, &theme, &handler).into_any_element();
        });
        assert!(off_acts.is_empty());

        let (_, on_acts) = record_click_actions(|| {
            let _ = render_bg_row(0, &run, true, &theme, &handler).into_any_element();
            let _ = render_bg_row(1, &done, true, &theme, &handler).into_any_element();
            let _ = render_bg_row(2, &fail, true, &theme, &handler).into_any_element();
            let _ = render_bg_row(3, &blank, true, &theme, &handler).into_any_element();
            let _ = render_preview_row(0, &pv, true, &theme, &handler).into_any_element();
        });
        assert_eq!(
            on_acts,
            vec![
                CA::stop_background_process("p:1"),
                CA::open_background_process("p:1"),
                CA::dismiss_background_process("p-2"),
                CA::open_background_process("p-2"),
                CA::dismiss_background_process("p-3"),
                CA::open_background_process("p-3"),
                CA::dismiss_preview_artifact("pv/1"),
            ]
        );
        // Duplicate ids get distinct GPUI element ids via index.
        let mut r0 = render_bg_row(0, &run, true, &theme, &handler);
        let mut r1 = render_bg_row(1, &run, true, &theme, &handler);
        assert_ne!(r0.interactivity().element_id, r1.interactivity().element_id);
        let _ = (r0.into_any_element(), r1.into_any_element());
    }
}

#[test]
fn encoded_actions_round_trip_and_never_collide_with_queue_or_hold_ids() {
    let cases = [
        (
            CA::stop_background_process("bg:1"),
            CA::STATUS_STOP_BG,
            "bg:1",
        ),
        (
            CA::open_background_process("bg:1"),
            CA::STATUS_OPEN_BG,
            "bg:1",
        ),
        (
            CA::dismiss_background_process("bg/2"),
            CA::STATUS_DISMISS_BG,
            "bg/2",
        ),
        (
            CA::dismiss_preview_artifact("pv:3"),
            CA::STATUS_DISMISS_PREVIEW,
            "pv:3",
        ),
        (
            CA::run_session_control("goal.pause"),
            CA::STATUS_SESSION_CONTROL,
            "goal.pause",
        ),
        (
            CA::open_teammate_wait("birch"),
            CA::TEAMMATE_WAIT_OPEN,
            "birch",
        ),
        (
            CA::dismiss_teammate_wait("del-9"),
            CA::TEAMMATE_WAIT_DISMISS,
            "del-9",
        ),
    ];
    for (act, prefix, want) in cases {
        assert!(act.is_status_stack_or_wait_action());
        assert_eq!(act.decode_encoded_payload(prefix), Some(want));
        let CA::ToggleQueuedExpand(raw) = &act else {
            panic!("expected ToggleQueuedExpand carrier");
        };
        assert_eq!(DetachedHoldAction::from_row_id(raw), None);
        assert!(!ComposerState::default().apply_action(act));
    }

    // Empty payload still reports is_status_stack_or_wait_action so it never hits queue_glue.
    let empty = CA::stop_background_process("");
    assert!(empty.is_status_stack_or_wait_action());
    assert_eq!(empty.decode_encoded_payload(CA::STATUS_STOP_BG), None);

    // Escaped ordinary queue row IDs never match our prefixes.
    for raw in [
        "q-1",
        "\0status-stack:stop-bg:x",
        "\0teammate-wait:open:y",
        "\0detached-hold:check:z",
    ] {
        let escaped = CA::ToggleQueuedExpand(DetachedHoldAction::encode_queue_row_id(raw));
        assert!(!escaped.is_status_stack_or_wait_action(), "raw={raw:?}");
    }
}
